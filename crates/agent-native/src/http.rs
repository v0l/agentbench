use std::sync::OnceLock;
use std::time::Duration;

pub fn builder_pinned(pin: &str) -> reqwest::ClientBuilder {
    let b = reqwest::Client::builder()
        .tls_backend_preconfigured(agentbench_core::pin::client_config(Some(pin)))
        .user_agent(format!("agentbench/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(30))
        .tcp_keepalive(Duration::from_secs(15))
        .tcp_keepalive_interval(Duration::from_secs(5))
        .tcp_keepalive_retries(3);
    #[cfg(target_os = "linux")]
    let b = b.tcp_user_timeout(Duration::from_secs(30));
    b
}

pub fn builder() -> reqwest::ClientBuilder {
    builder_pinned("")
}

pub fn pinned(pin: &str) -> reqwest::Client {
    if pin.trim().is_empty() {
        return client().clone();
    }
    builder_pinned(pin).build().expect("an http client")
}

pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| builder().build().expect("an http client"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "reaches the internet"]
    async fn https_works_with_the_bundled_roots() {
        let r = super::client().get("https://yalr.v0l.io/v1/models").send().await.unwrap();
        assert!(r.status().as_u16() < 500, "{}", r.status());
    }
}
