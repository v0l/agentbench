use agentbench_core::pin::CertInfo;
use std::sync::mpsc::{Receiver, channel};

pub enum Trust {
    Checking(Receiver<Result<Option<CertInfo>, String>>),
    Ask(CertInfo),
    Failed(String),
}

#[cfg(not(target_arch = "wasm32"))]
pub fn probe(url: &str, wake: impl Fn() + Send + 'static) -> Receiver<Result<Option<CertInfo>, String>> {
    let (tx, rx) = channel();
    let url = url.to_string();
    crate::spawn_blocking(move || {
        let _ = tx.send(agentbench_core::pin::needs_trust(&url, std::time::Duration::from_secs(8)));
        wake();
    });
    rx
}

#[cfg(target_arch = "wasm32")]
pub fn probe(_url: &str, _wake: impl Fn() + Send + 'static) -> Receiver<Result<Option<CertInfo>, String>> {
    let (tx, rx) = channel();
    let _ = tx.send(Ok(None));
    rx
}

pub fn needs_check(url: &str, pin: &str) -> bool {
    url.trim().starts_with("https://") && pin.trim().is_empty()
}

pub fn lines(info: &CertInfo) -> Vec<String> {
    vec![
        format!("fingerprint {}", info.fingerprint),
        format!("subject {}", info.subject),
        format!("valid {} to {}", info.not_before, info.not_after),
        format!("names {}", info.names.join(", ")),
    ]
}
