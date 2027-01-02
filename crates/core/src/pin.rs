#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Pinned,
    System,
    PlainLocal,
    PlainRemote,
}

impl Trust {
    pub fn label(self) -> &'static str {
        match self {
            Trust::Pinned => "pinned certificate",
            Trust::System => "system trusted certificate",
            Trust::PlainLocal => "plain http on this machine",
            Trust::PlainRemote => "plain http, the token travels in clear",
        }
    }

    pub fn warns(self) -> bool {
        self == Trust::PlainRemote
    }
}

pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[');
    let host = host.rsplit_once(']').map_or_else(
        || host.rsplit_once(':').filter(|(h, _)| !h.contains(':')).map_or(host, |(h, _)| h),
        |(h, _)| h,
    );
    host.is_empty() || matches!(host, "localhost" | "::1" | "0.0.0.0") || host.starts_with("127.")
}

pub fn trust_of(url: &str, pin: &str) -> Trust {
    let url = url.trim();
    let plain = !url.starts_with("https://");
    if !plain {
        return if pin.trim().is_empty() { Trust::System } else { Trust::Pinned };
    }
    if is_loopback_host(&crate::host_of(url)) { Trust::PlainLocal } else { Trust::PlainRemote }
}

pub fn same(a: &str, b: &str) -> bool {
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_ascii_uppercase();
    let (a, b) = (clean(a), clean(b));
    !a.is_empty() && a == b
}

pub const MISMATCH: &str = "certificate mismatch";

pub fn mismatch(error: &str) -> Option<(String, String)> {
    let at = error.find(MISMATCH)?;
    let text = &error[at..];
    let pinned = text.split("pinned ").nth(1)?.split_whitespace().next()?;
    let got = text.split("presented ").nth(1)?.split(|c: char| c.is_whitespace() || c == ',').next()?;
    Some((pinned.to_string(), got.trim_end_matches('.').to_string()))
}

#[cfg(feature = "pin")]
pub use tls::*;

#[cfg(not(feature = "pin"))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CertInfo {
    pub fingerprint: String,
    pub subject: String,
    pub not_before: String,
    pub not_after: String,
    pub names: Vec<String>,
    pub days_left: i64,
}

#[cfg(feature = "pin")]
mod tls {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::crypto::{WebPkiSupportedAlgorithms, ring};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{DigitallySignedStruct, SignatureScheme};
    use sha2::{Digest, Sha256};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    pub struct CertInfo {
        pub fingerprint: String,
        pub subject: String,
        pub not_before: String,
        pub not_after: String,
        pub names: Vec<String>,
        pub days_left: i64,
    }

    pub fn fingerprint(der: &[u8]) -> String {
        Sha256::digest(der).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
    }

    pub fn cert_info(der: &[u8]) -> Result<CertInfo, String> {
        let (_, cert) = x509_parser::parse_x509_certificate(der).map_err(|e| format!("not a certificate: {e}"))?;
        let mut names = Vec::new();
        if let Ok(Some(san)) = cert.subject_alternative_name() {
            for n in &san.value.general_names {
                match n {
                    x509_parser::extensions::GeneralName::DNSName(d) => names.push(d.to_string()),
                    x509_parser::extensions::GeneralName::IPAddress(b) => {
                        let ip = match b.len() {
                            4 => Some(std::net::IpAddr::from(<[u8; 4]>::try_from(*b).unwrap())),
                            16 => Some(std::net::IpAddr::from(<[u8; 16]>::try_from(*b).unwrap())),
                            _ => None,
                        };
                        names.extend(ip.map(|i| i.to_string()));
                    }
                    _ => {}
                }
            }
        }
        let v = cert.validity();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        Ok(CertInfo {
            fingerprint: fingerprint(der),
            subject: cert.subject().to_string(),
            not_before: v.not_before.to_datetime().date().to_string(),
            not_after: v.not_after.to_datetime().date().to_string(),
            names,
            days_left: (v.not_after.timestamp() - now).div_euclid(86_400),
        })
    }

    fn algorithms() -> WebPkiSupportedAlgorithms {
        ring::default_provider().signature_verification_algorithms
    }

    #[derive(Debug)]
    struct Pinned {
        want: String,
        algs: WebPkiSupportedAlgorithms,
    }

    impl ServerCertVerifier for Pinned {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _name: &ServerName<'_>,
            _ocsp: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            let got = fingerprint(end_entity.as_ref());
            if super::same(&got, &self.want) {
                Ok(ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General(format!(
                    "{}: pinned {} but the server presented {}",
                    super::MISMATCH,
                    pretty(&self.want),
                    got
                )))
            }
        }

        fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(m, c, d, &self.algs)
        }

        fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(m, c, d, &self.algs)
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            self.algs.supported_schemes()
        }
    }

    #[derive(Debug, Default)]
    struct Capture {
        seen: Mutex<Option<Vec<u8>>>,
    }

    impl ServerCertVerifier for Capture {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _name: &ServerName<'_>,
            _ocsp: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = Some(end_entity.as_ref().to_vec());
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(m, c, d, &algorithms())
        }

        fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(m, c, d, &algorithms())
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            algorithms().supported_schemes()
        }
    }

    pub fn pretty(fp: &str) -> String {
        let hex: String = fp.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>().to_ascii_uppercase();
        hex.as_bytes().chunks(2).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join(":")
    }

    fn builder() -> rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier> {
        rustls::ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("the ring provider supports the default TLS versions")
    }

    fn roots_config() -> rustls::ClientConfig {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        builder().with_root_certificates(roots).with_no_client_auth()
    }

    pub fn client_config(pin: Option<&str>) -> rustls::ClientConfig {
        match pin.map(str::trim).filter(|p| !p.is_empty()) {
            None => roots_config(),
            Some(want) => builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(Pinned { want: want.to_string(), algs: algorithms() }))
                .with_no_client_auth(),
        }
    }

    fn host_port(url: &str) -> Result<(String, u16), String> {
        let rest = url.trim().strip_prefix("https://").ok_or_else(|| format!("{url} is not an https address"))?;
        let auth = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let auth = auth.rsplit('@').next().unwrap_or_default();
        let (host, port) = match auth.strip_prefix('[') {
            Some(v6) => {
                let (h, tail) = v6.split_once(']').ok_or("bad address")?;
                (h.to_string(), tail.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(443))
            }
            None => match auth.rsplit_once(':') {
                Some((h, p)) => (h.to_string(), p.parse().map_err(|_| format!("bad port in {url}"))?),
                None => (auth.to_string(), 443),
            },
        };
        if host.is_empty() { Err(format!("no host in {url}")) } else { Ok((host, port)) }
    }

    fn handshake(url: &str, config: rustls::ClientConfig, wait: Duration) -> Result<(), String> {
        use std::net::ToSocketAddrs;
        let (host, port) = host_port(url)?;
        let name = ServerName::try_from(host.clone()).map_err(|e| format!("{host}: {e}"))?;
        let mut conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?;
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| format!("{host}: {e}"))?
            .next()
            .ok_or_else(|| format!("{host} has no address"))?;
        let mut tcp = std::net::TcpStream::connect_timeout(&addr, wait).map_err(|e| format!("{host}:{port}: {e}"))?;
        tcp.set_read_timeout(Some(wait)).ok();
        tcp.set_write_timeout(Some(wait)).ok();
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn fetch(url: &str, wait: Duration) -> Result<CertInfo, String> {
        let capture = Arc::new(Capture::default());
        let config = builder().dangerous().with_custom_certificate_verifier(capture.clone()).with_no_client_auth();
        handshake(url, config, wait)?;
        let der = capture.seen.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or("the server sent no certificate")?;
        cert_info(&der)
    }

    pub fn needs_trust(url: &str, wait: Duration) -> Result<Option<CertInfo>, String> {
        match handshake(url, roots_config(), wait) {
            Ok(()) => Ok(None),
            Err(_) => fetch(url, wait).map(Some),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_url_and_pin_say_how_the_connection_is_trusted() {
        assert_eq!(trust_of("https://10.0.0.2:7420", "AB:CD"), Trust::Pinned);
        assert_eq!(trust_of("https://agentbench.example.com", ""), Trust::System);
        assert_eq!(trust_of("http://127.0.0.1:7420", ""), Trust::PlainLocal);
        assert_eq!(trust_of("http://localhost:7420", ""), Trust::PlainLocal);
        assert_eq!(trust_of("http://[::1]:7420", ""), Trust::PlainLocal);
        assert_eq!(trust_of("http://10.0.0.2:7420", ""), Trust::PlainRemote);
        assert!(trust_of("http://10.0.0.2:7420", "").warns());
        assert!(!trust_of("http://127.0.0.1:7420", "").warns());
    }

    #[test]
    fn fingerprints_compare_without_case_or_separators() {
        assert!(same("ab:cd:01", "ABCD01"));
        assert!(!same("ab:cd:01", "ab:cd:02"));
        assert!(!same("", ""));
    }

    #[test]
    fn a_mismatch_error_gives_back_both_fingerprints() {
        let e = format!("error sending request: unexpected error: {MISMATCH}: pinned AA:BB but the server presented CC:DD");
        assert_eq!(mismatch(&e), Some(("AA:BB".to_string(), "CC:DD".to_string())));
        assert_eq!(mismatch("connection refused"), None);
    }
}
