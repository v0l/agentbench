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

pub(super) fn read_request(s: &mut impl Read) -> Vec<u8> {
    let mut got = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let Ok(n) = s.read(&mut buf) else { return got };
        got.extend_from_slice(&buf[..n]);
        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let want = String::from_utf8_lossy(&got[..end])
                .lines()
                .find_map(|l| {
                    l.to_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if got.len() >= end + 4 + want {
                return got;
            }
        }
        if n == 0 {
            return got;
        }
    }
}

#[test]
fn a_binary_request_body_is_read_to_its_last_byte() {
    struct Chunks(std::io::Cursor<Vec<u8>>);
    impl Read for Chunks {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(100);
            self.0.read(&mut buf[..n])
        }
    }
    let mut request = b"POST / HTTP/1.1\r\ncontent-length: 1000\r\n\r\n".to_vec();
    request.extend([0xcd; 1000]);
    let mut s = Chunks(std::io::Cursor::new(request.clone()));
    read_request(&mut s);
    assert_eq!(s.0.position(), request.len() as u64);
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
