use std::io::{Read, Write};
use std::sync::Arc;

pub struct Secure {
    pub url: String,
    pub pin: String,
    _dir: tempfile::TempDir,
}

fn config(id: &agentbench_server::tls::Identity) -> Arc<rustls::ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let key = rustls::pki_types::PrivateKeyDer::try_from(id.key_der.clone()).unwrap();
    let cert = rustls::pki_types::CertificateDer::from(id.cert_der.clone());
    Arc::new(
        rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    )
}

fn read_request(s: &mut impl Read) {
    let mut got = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let Ok(n) = s.read(&mut buf) else { return };
        got.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&got).to_string();
        if let Some((head, rest)) = text.split_once("\r\n\r\n") {
            let want = head
                .lines()
                .find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if rest.len() >= want {
                return;
            }
        }
        if n == 0 {
            return;
        }
    }
}

pub fn serve(headers: &'static str, body: Vec<u8>) -> Secure {
    let dir = tempfile::tempdir().unwrap();
    let id = agentbench_server::tls::write_new(dir.path(), "127.0.0.1:0".parse().unwrap()).unwrap();
    let pin = id.fingerprint();
    let config = config(&id);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for tcp in listener.incoming() {
            let Ok(tcp) = tcp else { continue };
            let config = config.clone();
            let body = body.clone();
            std::thread::spawn(move || {
                let Ok(conn) = rustls::ServerConnection::new(config) else { return };
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                if tls.conn.complete_io(&mut tls.sock).is_err() {
                    return;
                }
                read_request(&mut tls);
                let head = format!(
                    "HTTP/1.1 200 OK\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = tls.write_all(head.as_bytes());
                let _ = tls.write_all(&body);
                let _ = tls.flush();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            });
        }
    });
    Secure { url, pin, _dir: dir }
}
