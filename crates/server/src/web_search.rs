use agent_core::web::{self, search, stats};

pub use agent_core::web::{ProviderConfig, Settings};
use agentbench_core::{WebSearchProvider, WebSearchStatus, WebSearchTestResult, WebSearchTestRow};
use std::time::Duration;

pub fn configure(settings: web::Settings) {
    for provider in search::Plan::for_query(&settings, "", &[]).keyed {
        if let Some(key) = &provider.key {
            agent_native::secrets::guard(agent_native::secrets::Guarded::WebSearchKey, key);
        }
    }
    search::configure(settings);
}

fn group(g: web::ProviderGroup) -> &'static str {
    match g {
        web::ProviderGroup::Keyed => "keyed",
        web::ProviderGroup::Site => "site",
        web::ProviderGroup::Scraper => "scraper",
    }
}

pub fn status() -> WebSearchStatus {
    let counts = stats::global().snapshot();
    let providers = search::listed(&search::settings())
        .into_iter()
        .map(|l| {
            let c = counts.get(&l.name).cloned().unwrap_or_default();
            WebSearchProvider {
                group: group(l.group).into(),
                problem: l.problem,
                ok: c.ok,
                junk: c.junk,
                empty: c.empty,
                failed: c.failed,
                avg_ms: c.avg_ms(),
                last_error: c.last_error,
                dead: c.dead,
                name: l.name,
            }
        })
        .collect();
    WebSearchStatus { providers, configured_in: "[web_search] in agentbench.toml".into() }
}

pub async fn test(queries: Vec<String>) -> WebSearchTestResult {
    let mut queries: Vec<String> =
        queries.into_iter().map(|q| q.trim().to_string()).filter(|q| !q.is_empty()).take(10).collect();
    if queries.is_empty() {
        queries = search::AUDIT_QUERIES.iter().map(|q| q.to_string()).collect();
    }
    let rows = search::probe(&search::settings(), &queries, stats::global())
        .await
        .into_iter()
        .map(|r| WebSearchTestRow {
            provider: r.provider,
            query: r.query,
            results: r.results as u32,
            relevant: r.relevant as u32,
            best: r.best,
            ms: r.ms,
            error: r.error,
        })
        .collect();
    WebSearchTestResult { rows }
}

pub fn spawn_alerts(store: crate::store::Store) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            for alert in stats::global().take_alerts() {
                tracing::warn!("{alert}");
                let _ = store.log_autopilot(None, None, &alert);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_lists_every_provider_with_what_it_needs() {
        configure(web::Settings::default());
        let st = status();
        let find = |n: &str| st.providers.iter().find(|p| p.name == n).cloned().unwrap();
        assert_eq!(find("Brave API").group, "keyed");
        if std::env::var("BRAVE_SEARCH_API_KEY").is_err() {
            assert!(find("Brave API").problem.contains("BRAVE_SEARCH_API_KEY"));
        }
        assert_eq!(find("DuckDuckGo").group, "scraper");
        assert_eq!(find("DuckDuckGo").problem, "");
        assert_eq!(find("GitHub").group, "site");
        assert!(st.configured_in.contains("agentbench.toml"));
    }

    #[test]
    fn the_config_section_reads_from_toml() {
        let c: crate::Config = toml::from_str(
            r#"
            [web_search]
            sites = false
            deadline_secs = 10

            [[web_search.providers]]
            type = "searxng"
            url = "https://searx.example"

            [[web_search.providers]]
            type = "brave"
            key_env = "MY_BRAVE_KEY"
            "#,
        )
        .unwrap();
        assert!(!c.web_search.sites);
        assert!(c.web_search.scrapers);
        assert_eq!(c.web_search.deadline_secs, 10);
        assert_eq!(c.web_search.providers.len(), 2);
        assert_eq!(c.web_search.providers[1].key_env, "MY_BRAVE_KEY");
        let none: crate::Config = toml::from_str("").unwrap();
        assert_eq!(none.web_search, web::Settings::default());
    }
}
