use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl Identity {
    pub fn fingerprint(&self) -> String {
        agentbench_core::pin::fingerprint(&self.cert_der)
    }

    pub fn info(&self) -> Result<agentbench_core::pin::CertInfo, String> {
        agentbench_core::pin::cert_info(&self.cert_der)
    }
}

pub fn dir(home: &Path) -> PathBuf {
    home.join("tls")
}

fn names_for(listen: SocketAddr) -> Vec<String> {
    let mut names = vec!["localhost".to_string(), "127.0.0.1".to_string(), "::1".to_string()];
    if !listen.ip().is_unspecified() {
        names.push(listen.ip().to_string());
    }
    if let Ok(host) = sysinfo::System::host_name() {
        names.push(host);
    }
    if let Some(ip) = crate::connect::route_address() {
        names.push(ip.to_string());
    }
    names.sort();
    names.dedup();
    names
}

fn generate(names: Vec<String>) -> Result<(String, String), String> {
    let key = rcgen::KeyPair::generate().map_err(|e| e.to_string())?;
    let mut params = rcgen::CertificateParams::new(names).map_err(|e| e.to_string())?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "agentbench");
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::days(1);
    params.not_after = now + time::Duration::days(3650);
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    Ok((cert.pem(), key.serialize_pem()))
}

fn private_write(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(windows)]
    restrict_key(path)?;
    Ok(())
}

#[cfg(windows)]
pub fn key_acl_args(path: &Path, account: &str) -> Vec<String> {
    vec![
        path.display().to_string(),
        "/inheritance:r".into(),
        "/grant:r".into(),
        format!("{account}:F"),
        "/grant:r".into(),
        "*S-1-5-32-544:F".into(),
    ]
}

#[cfg(windows)]
fn restrict_key(path: &Path) -> Result<(), String> {
    let account = std::env::var("USERNAME").map_err(|_| "USERNAME is not set".to_string())?;
    let out = std::process::Command::new("icacls")
        .args(key_acl_args(path, &account))
        .output()
        .map_err(|e| format!("icacls: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("icacls refused {}: {}", path.display(), String::from_utf8_lossy(&out.stdout).trim()))
    }
}

pub fn write_new(home: &Path, listen: SocketAddr) -> Result<Identity, String> {
    let dir = dir(home);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (cert, key) = generate(names_for(listen))?;
    private_write(&dir.join("server.key"), &key)?;
    std::fs::write(dir.join("server.crt"), &cert).map_err(|e| e.to_string())?;
    load(home)?.ok_or_else(|| "the certificate was not written".to_string())
}

pub fn load(home: &Path) -> Result<Option<Identity>, String> {
    use rustls::pki_types::pem::PemObject;
    let dir = dir(home);
    let (crt, key) = (dir.join("server.crt"), dir.join("server.key"));
    if !crt.is_file() || !key.is_file() {
        return Ok(None);
    }
    let cert = rustls::pki_types::CertificateDer::from_pem_file(&crt).map_err(|e| format!("{}: {e}", crt.display()))?;
    let key = rustls::pki_types::PrivateKeyDer::from_pem_file(&key).map_err(|e| format!("{}: {e}", key.display()))?;
    Ok(Some(Identity { cert_der: cert.as_ref().to_vec(), key_der: key.secret_der().to_vec() }))
}

pub fn ensure(home: &Path, listen: SocketAddr) -> Result<Identity, String> {
    match load(home)? {
        Some(id) => Ok(id),
        None => write_new(home, listen),
    }
}

pub fn acceptor(id: &Identity) -> Result<tokio_rustls::TlsAcceptor, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = rustls::pki_types::PrivateKeyDer::try_from(id.key_der.clone()).map_err(|e| e.to_string())?;
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![rustls::pki_types::CertificateDer::from(id.cert_der.clone())], key)
        .map_err(|e| e.to_string())?;
    let mut config = config;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

pub fn health(id: &Identity, listen: SocketAddr) -> Vec<String> {
    let mut out = Vec::new();
    match id.info() {
        Ok(info) => {
            if info.days_left < 30 {
                out.push(format!("the certificate expires in {} days: run `agentbench-server tls rotate`", info.days_left.max(0)));
            }
            let ip = listen.ip();
            if !ip.is_unspecified() && !info.names.iter().any(|n| *n == ip.to_string()) {
                out.push(format!("the certificate does not name {ip}: run `agentbench-server tls rotate`"));
            }
        }
        Err(e) => out.push(format!("the certificate cannot be read: {e}")),
    }
    out
}

pub struct Tls {
    pub acceptor: tokio_rustls::TlsAcceptor,
    pub allow_plain: bool,
}

pub enum Stream {
    Plain(tokio::net::TcpStream),
    Secure(Box<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>),
}

use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

impl AsyncRead for Stream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Secure(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Stream::Secure(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_flush(cx),
            Stream::Secure(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Secure(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

pub fn plain_allowed(peer: SocketAddr, allow_plain: bool) -> bool {
    allow_plain || peer.ip().is_loopback()
}

pub struct TlsListener {
    rx: tokio::sync::mpsc::Receiver<(Stream, SocketAddr)>,
    addr: SocketAddr,
}

impl TlsListener {
    pub fn new(listener: tokio::net::TcpListener, acceptor: tokio_rustls::TlsAcceptor, allow_plain: bool) -> std::io::Result<TlsListener> {
        let addr = listener.local_addr()?;
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        tokio::spawn(async move {
            let told = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
            loop {
                let Ok((tcp, peer)) = listener.accept().await else {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                };
                let (tx, acceptor, told) = (tx.clone(), acceptor.clone(), told.clone());
                let _ = tcp.set_nodelay(true);
                tokio::spawn(async move {
                    let mut first = [0u8; 1];
                    let peeked = tokio::time::timeout(std::time::Duration::from_secs(10), tcp.peek(&mut first)).await;
                    if !matches!(peeked, Ok(Ok(1))) {
                        return;
                    }
                    let plain_ok = plain_allowed(peer, allow_plain);
                    let stream = if first[0] == 0x16 {
                        match tokio::time::timeout(std::time::Duration::from_secs(10), acceptor.accept(tcp)).await {
                            Ok(Ok(s)) => Stream::Secure(Box::new(s)),
                            _ => return,
                        }
                    } else if plain_ok {
                        Stream::Plain(tcp)
                    } else {
                        let first_time = told.lock().unwrap_or_else(|e| e.into_inner()).insert(peer.ip());
                        if first_time {
                            tracing::warn!("plain http refused from {}; pair again or set [tls] allow_plain", peer.ip());
                        }
                        return;
                    };
                    let _ = tx.send((stream, peer)).await;
                });
            }
        });
        Ok(TlsListener { rx, addr })
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = Stream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Some(next) = self.rx.recv().await {
                return next;
            }
            std::future::pending::<()>().await;
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.addr)
    }
}

pub fn refuse_plain(listen: SocketAddr, tls_on: bool, allow_plain: bool) -> Result<(), String> {
    if !tls_on && !allow_plain && !listen.ip().is_loopback() {
        return Err(format!(
            "{listen} is not a loopback address and TLS is off. Turn TLS on, listen on 127.0.0.1, or set `[tls] allow_plain = true` in agentbench.toml to serve plain http on purpose"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_certificate_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let a = ensure(dir.path(), at("127.0.0.1:7420")).unwrap();
        let b = ensure(dir.path(), at("127.0.0.1:7420")).unwrap();
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert!(a.info().unwrap().days_left > 3600);
        assert!(a.info().unwrap().names.contains(&"127.0.0.1".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn the_key_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        ensure(dir.path(), at("127.0.0.1:7420")).unwrap();
        let mode = std::fs::metadata(super::dir(dir.path()).join("server.key")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(windows)]
    #[test]
    fn the_key_acl_grants_only_the_account_and_administrators() {
        let args = key_acl_args(Path::new("k"), "svc");
        assert!(args.contains(&"/inheritance:r".to_string()));
        assert_eq!(args.iter().filter(|a| a.ends_with(":F")).count(), 2);
        assert!(args.contains(&"svc:F".to_string()) && args.contains(&"*S-1-5-32-544:F".to_string()));
    }

    #[test]
    fn rotating_changes_the_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let a = ensure(dir.path(), at("127.0.0.1:7420")).unwrap();
        let b = write_new(dir.path(), at("127.0.0.1:7420")).unwrap();
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn a_public_listen_with_tls_off_is_refused() {
        assert!(refuse_plain(at("0.0.0.0:7420"), false, false).unwrap_err().contains("TLS is off"));
        assert!(refuse_plain(at("10.0.0.2:7420"), false, false).is_err());
        assert!(refuse_plain(at("127.0.0.1:7420"), false, false).is_ok());
        assert!(refuse_plain(at("0.0.0.0:7420"), true, false).is_ok());
        assert!(refuse_plain(at("0.0.0.0:7420"), false, true).is_ok());
    }

    async fn serve_once(home: &Path) -> (String, Identity) {
        let id = ensure(home, at("127.0.0.1:0")).unwrap();
        let store = crate::store::Store::open(&home.join("t.db")).unwrap();
        store.set_setting("token", "secret").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let (id2, models) = (Identity { cert_der: id.cert_der.clone(), key_der: id.key_der.clone() }, home.join("models"));
        tokio::spawn(async move {
            let _ = crate::serve_agents_secure(store, vec![], &id2, listener, models, std::future::pending()).await;
        });
        (url, id)
    }

    #[tokio::test]
    async fn a_pinned_client_connects_and_a_wrong_pin_or_no_pin_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (url, id) = serve_once(dir.path()).await;
        let get = |pin: String| {
            let url = format!("{url}/health");
            async move { crate::http::pinned(&pin).get(url).send().await.map_err(|e| agent_core::http::describe(&e)) }
        };
        let ok = get(id.fingerprint()).await.unwrap();
        assert!(ok.status().is_success());
        let wrong = "AA:BB:CC".to_string();
        let e = get(wrong).await.unwrap_err();
        let (pinned, got) = agentbench_core::pin::mismatch(&e).unwrap_or_else(|| panic!("{e}"));
        assert_eq!(pinned, "AA:BB:CC");
        assert_eq!(got, id.fingerprint());
        assert!(get(String::new()).await.is_err(), "a self signed certificate needs a pin");
    }

    #[tokio::test]
    async fn the_old_pin_is_refused_after_a_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let old = ensure(dir.path(), at("127.0.0.1:0")).unwrap().fingerprint();
        write_new(dir.path(), at("127.0.0.1:0")).unwrap();
        let (url, now) = serve_once(dir.path()).await;
        assert_ne!(old, now.fingerprint());
        let e = crate::http::pinned(&old).get(format!("{url}/health")).send().await.map_err(|e| agent_core::http::describe(&e)).unwrap_err();
        assert!(agentbench_core::pin::mismatch(&e).is_some(), "{e}");
        assert!(crate::http::pinned(&now.fingerprint()).get(format!("{url}/health")).send().await.is_ok());
    }

    #[tokio::test]
    async fn the_certificate_is_fetched_for_the_trust_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let (url, id) = serve_once(dir.path()).await;
        let seen = tokio::task::spawn_blocking(move || agentbench_core::pin::needs_trust(&url, std::time::Duration::from_secs(5))).await.unwrap().unwrap();
        let info = seen.expect("not trusted by the roots");
        assert_eq!(info.fingerprint, id.fingerprint());
        assert_eq!(info.subject, "CN=agentbench");
    }

    #[tokio::test]
    async fn plain_http_still_answers_on_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _) = serve_once(dir.path()).await;
        let r = crate::http::client().get(format!("{}/health", url.replace("https", "http"))).send().await.unwrap();
        assert!(r.status().is_success());
    }

    #[tokio::test]
    async fn plain_http_from_another_address_needs_allow_plain() {
        let Some(lan) = crate::connect::route_address() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let id = ensure(dir.path(), at("0.0.0.0:0")).unwrap();
        let mut answers = Vec::new();
        for allow in [true, false] {
            let store = crate::store::Store::open(&dir.path().join(format!("p{allow}.db"))).unwrap();
            store.set_setting("token", "secret").unwrap();
            let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let id2 = Identity { cert_der: id.cert_der.clone(), key_der: id.key_der.clone() };
            let models = dir.path().join("models");
            tokio::spawn(async move {
                let _ = crate::serve_agents_tls(store, vec![], &id2, allow, listener, models, std::future::pending()).await;
            });
            let r = crate::http::client().get(format!("http://{lan}:{port}/health")).timeout(std::time::Duration::from_secs(3)).send().await;
            answers.push(r.is_ok_and(|r| r.status().is_success()));
            let loopback = crate::http::client().get(format!("http://127.0.0.1:{port}/health")).send().await;
            assert!(loopback.is_ok_and(|r| r.status().is_success()), "loopback plain http always works");
        }
        assert_eq!(answers, vec![true, false]);
    }

    #[test]
    fn only_loopback_may_use_plain_http_unless_allowed() {
        assert!(plain_allowed(at("127.0.0.1:5"), false));
        assert!(!plain_allowed(at("10.0.0.5:5"), false));
        assert!(plain_allowed(at("10.0.0.5:5"), true));
    }

    #[test]
    fn a_certificate_missing_the_listen_address_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let id = ensure(dir.path(), at("127.0.0.1:7420")).unwrap();
        assert!(health(&id, at("127.0.0.1:7420")).is_empty());
        assert!(health(&id, at("203.0.113.9:7420"))[0].contains("203.0.113.9"));
    }
}
