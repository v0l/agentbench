use super::relevance::{Weight, terms};
use super::{Hit, scrape, sel, squash};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Duration;
use url::Url;

pub const TEXT_BROWSER: &str = "Lynx/2.9.0 libwww-FM/2.14";
pub const PROVIDER_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub providers: Vec<ProviderConfig>,
    pub scrapers: bool,
    pub sites: bool,
    pub deadline_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { providers: Vec::new(), scrapers: true, sites: true, deadline_secs: 25 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub url: String,
    pub key_env: String,
    pub key_file: String,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    DuckDuckGo,
    DuckDuckGoLite,
    Bing,
    Brave,
    BraveApi,
    Searxng,
    Kagi,
    Tavily,
    Exa,
    GitHub,
    GitHubCode,
    Crates,
    PyPi,
    HuggingFace,
    Arxiv,
    StackOverflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Keyed,
    Site,
    Scraper,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s.trim().to_lowercase().replace(['-', '_', ' '], "").as_str() {
            "brave" | "braveapi" | "bravesearch" => Kind::BraveApi,
            "searxng" | "searx" => Kind::Searxng,
            "kagi" => Kind::Kagi,
            "tavily" => Kind::Tavily,
            "exa" => Kind::Exa,
            "duckduckgo" | "ddg" => Kind::DuckDuckGo,
            "duckduckgolite" | "ddglite" => Kind::DuckDuckGoLite,
            "bing" => Kind::Bing,
            "bravehtml" | "bravescraper" => Kind::Brave,
            _ => return None,
        })
    }

    pub fn group(self) -> Group {
        match self {
            Kind::DuckDuckGo | Kind::DuckDuckGoLite | Kind::Bing | Kind::Brave => Group::Scraper,
            Kind::BraveApi | Kind::Searxng | Kind::Kagi | Kind::Tavily | Kind::Exa => Group::Keyed,
            _ => Group::Site,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::DuckDuckGo => "DuckDuckGo",
            Kind::DuckDuckGoLite => "DuckDuckGo lite",
            Kind::Bing => "Bing",
            Kind::Brave => "Brave",
            Kind::BraveApi => "Brave API",
            Kind::Searxng => "SearXNG",
            Kind::Kagi => "Kagi",
            Kind::Tavily => "Tavily",
            Kind::Exa => "Exa",
            Kind::GitHub => "GitHub",
            Kind::GitHubCode => "GitHub code",
            Kind::Crates => "crates.io",
            Kind::PyPi => "PyPI",
            Kind::HuggingFace => "Hugging Face",
            Kind::Arxiv => "arXiv",
            Kind::StackOverflow => "Stack Overflow",
        }
    }

    pub fn default_url(self) -> &'static str {
        match self {
            Kind::DuckDuckGo => scrape::DUCKDUCKGO_URL,
            Kind::DuckDuckGoLite => scrape::DUCKDUCKGO_LITE_URL,
            Kind::Bing => scrape::BING_URL,
            Kind::Brave => scrape::BRAVE_URL,
            Kind::BraveApi => "https://api.search.brave.com/res/v1/web/search",
            Kind::Searxng => "",
            Kind::Kagi => "https://kagi.com/api/v0/search",
            Kind::Tavily => "https://api.tavily.com/search",
            Kind::Exa => "https://api.exa.ai/search",
            Kind::GitHub => "https://api.github.com/search/repositories",
            Kind::GitHubCode => "https://api.github.com/search/code",
            Kind::Crates => "https://crates.io/api/v1/crates",
            Kind::PyPi => "https://pypi.org/pypi",
            Kind::HuggingFace => "https://huggingface.co/api/models",
            Kind::Arxiv => "https://export.arxiv.org/api/query",
            Kind::StackOverflow => "https://api.stackexchange.com/2.3/search/advanced",
        }
    }

    pub fn key_env(self) -> &'static str {
        match self {
            Kind::BraveApi => "BRAVE_SEARCH_API_KEY",
            Kind::Kagi => "KAGI_API_KEY",
            Kind::Tavily => "TAVILY_API_KEY",
            Kind::Exa => "EXA_API_KEY",
            Kind::Searxng => "SEARXNG_API_KEY",
            _ => "",
        }
    }

    pub fn needs_key(self) -> bool {
        matches!(self, Kind::BraveApi | Kind::Kagi | Kind::Tavily | Kind::Exa | Kind::GitHubCode)
    }

    pub const KEYED: [Kind; 5] = [Kind::BraveApi, Kind::Searxng, Kind::Kagi, Kind::Tavily, Kind::Exa];
    pub const SCRAPERS: [Kind; 4] = [Kind::DuckDuckGo, Kind::DuckDuckGoLite, Kind::Bing, Kind::Brave];
}

#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
    pub name: String,
    pub kind: Kind,
    pub url: String,
    pub key: Option<String>,
    pub key_hint: String,
}

impl Provider {
    pub fn new(kind: Kind) -> Provider {
        Provider {
            name: kind.label().into(),
            kind,
            url: kind.default_url().into(),
            key: None,
            key_hint: kind.key_env().into(),
        }
    }

    pub fn at(kind: Kind, url: impl Into<String>) -> Provider {
        Provider { url: url.into(), ..Provider::new(kind) }
    }

    pub fn ready(&self) -> Result<(), String> {
        if self.url.trim().is_empty() {
            return Err(format!("{} has no url set", self.name));
        }
        if self.kind.needs_key() && self.key.is_none() {
            return Err(format!("{} needs a key: set {}", self.name, self.key_hint));
        }
        Ok(())
    }
}

fn expand_home(path: &str) -> std::path::PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => path.into(),
    }
}

fn read_key(env: &str, file: &str, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let from_env = (!env.trim().is_empty()).then(|| get(env.trim())).flatten();
    let from_file = || {
        (!file.trim().is_empty())
            .then(|| std::fs::read_to_string(expand_home(file.trim())).ok())
            .flatten()
    };
    from_env.or_else(from_file).map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

pub fn keyed_providers(settings: &Settings, get: &dyn Fn(&str) -> Option<String>) -> Vec<Provider> {
    let mut out: Vec<Provider> = Vec::new();
    for c in settings.providers.iter().filter(|c| !c.disabled) {
        let Some(kind) = Kind::parse(&c.kind) else { continue };
        let env = if c.key_env.trim().is_empty() { kind.key_env() } else { c.key_env.trim() };
        let mut p = Provider::new(kind);
        if !c.name.trim().is_empty() {
            p.name = c.name.trim().into();
        }
        if !c.url.trim().is_empty() {
            p.url = c.url.trim().trim_end_matches('/').into();
        }
        p.key = read_key(env, &c.key_file, get);
        p.key_hint = if c.key_file.trim().is_empty() { env.into() } else { c.key_file.clone() };
        out.push(p);
    }
    for kind in Kind::KEYED {
        let configured = settings.providers.iter().any(|c| Kind::parse(&c.kind) == Some(kind));
        if configured || kind == Kind::Searxng {
            continue;
        }
        if let Some(key) = read_key(kind.key_env(), "", get) {
            out.push(Provider { key: Some(key), ..Provider::new(kind) });
        }
    }
    out
}

pub fn scrapers(settings: &Settings) -> Vec<Provider> {
    if !settings.scrapers {
        return Vec::new();
    }
    Kind::SCRAPERS
        .into_iter()
        .filter(|k| !settings.providers.iter().any(|c| Kind::parse(&c.kind) == Some(*k)))
        .map(Provider::new)
        .collect()
}

pub fn github_token() -> Option<String> {
    static TOKEN: OnceLock<Option<String>> = OnceLock::new();
    TOKEN
        .get_or_init(|| {
            let env = ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|k| std::env::var(k).ok());
            env.or_else(|| {
                let out = std::process::Command::new("gh")
                    .args(["auth", "token"])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output()
                    .ok()?;
                out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
            })
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
        })
        .clone()
}

fn identifiers(query: &str) -> Vec<String> {
    terms(query).into_iter().filter(|t| t.weight == Weight::Identifier).map(|t| t.text).collect()
}

fn mentions(words: &[String], domains: &[String], names: &[&str], hosts: &[&str]) -> bool {
    words.iter().any(|w| names.contains(&w.as_str()))
        || domains.iter().any(|d| {
            let d = d.trim().to_lowercase();
            !d.starts_with('-') && hosts.iter().any(|h| d == *h || d.ends_with(&format!(".{h}")))
        })
}

fn code_like(word: &str) -> bool {
    word.chars().next().is_some_and(char::is_alphabetic)
        && (word.contains('_')
            || (word.chars().any(|c| c.is_ascii_digit()) && word.chars().any(char::is_alphabetic)))
        && !word.starts_with("cve")
}

pub fn repo_names(query: &str) -> Vec<(String, String)> {
    let ok = |s: &str| {
        !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    query
        .split_whitespace()
        .filter(|w| !w.contains("://") && w.matches('/').count() == 1)
        .filter_map(|w| {
            let (o, r) = w.trim_matches(|c: char| !c.is_ascii_alphanumeric()).split_once('/')?;
            let r = r.split('@').next().unwrap_or(r);
            (ok(o) && ok(r) && !o.contains('.')).then(|| (o.to_string(), r.to_string()))
        })
        .take(2)
        .collect()
}

fn model_name(word: &str) -> bool {
    let letters = word.chars().filter(|c| c.is_alphabetic()).count();
    word.chars().next().is_some_and(char::is_alphabetic)
        && letters >= 3
        && word.chars().any(|c| c.is_ascii_digit())
        && word.chars().count() >= 5
        && !word.starts_with("cve")
}

fn code_symbol(word: &str) -> bool {
    let parts: Vec<&str> = word.split('_').filter(|p| !p.is_empty()).collect();
    parts.len() >= 2 && word.chars().count() >= 6
}

pub fn site_providers(query: &str, domains: &[String]) -> Vec<Provider> {
    let words: Vec<String> = query
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '-')))
        .map(|w| w.trim_matches(['.', '-']).to_lowercase())
        .filter(|w| !w.is_empty())
        .collect();
    let ids = identifiers(query);
    let restricted = domains.iter().any(|d| !d.trim().starts_with('-'));
    let mut out = Vec::new();
    let explicit = |names: &[&str], hosts: &[&str]| mentions(&words, domains, names, hosts);
    let github = explicit(&["github", "repo", "repository"], &["github.com"]);
    let code = ids.iter().any(|w| code_like(w) && w.chars().count() >= 5);
    let symbol = ids.iter().any(|w| code_symbol(w));
    if github || (code && !restricted) {
        out.push(Provider::new(Kind::GitHub));
    }
    if symbol && (github || !restricted) && let Some(token) = github_token() {
        out.push(Provider { key: Some(token), ..Provider::new(Kind::GitHubCode) });
    }
    let model = ids.iter().any(|w| model_name(w));
    if explicit(&["huggingface", "hf"], &["huggingface.co", "hf.co"]) || (model && !restricted) {
        out.push(Provider::new(Kind::HuggingFace));
    }
    if explicit(&["crate", "crates", "crates.io", "docs.rs", "rust"], &["crates.io", "docs.rs", "lib.rs"]) {
        out.push(Provider::new(Kind::Crates));
    }
    if explicit(&["pypi", "pip", "python"], &["pypi.org"]) {
        out.push(Provider::new(Kind::PyPi));
    }
    if explicit(&["arxiv", "paper", "papers"], &["arxiv.org"]) {
        out.push(Provider::new(Kind::Arxiv));
    }
    if explicit(&["stackoverflow", "stackexchange"], &["stackoverflow.com", "stackexchange.com"]) {
        out.push(Provider::new(Kind::StackOverflow));
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Failure(pub String);

fn status_failure(name: &str, status: reqwest::StatusCode) -> Failure {
    Failure(match status.as_u16() {
        202 => format!("{name}: 202, a bot check"),
        401 | 403 if name.contains("API") => format!("{name}: {status}, the key was refused"),
        403 => format!("{name}: 403, blocked"),
        429 => format!("{name}: 429, rate limited"),
        _ => format!("{name}: {status}"),
    })
}

fn send_failure(name: &str, e: reqwest::Error) -> Failure {
    if e.is_timeout() {
        Failure(format!("{name}: timed out"))
    } else {
        Failure(format!("{name}: {}", super::client_error(e)))
    }
}

fn plain(query: &str) -> String {
    query.replace('"', "")
}

fn site_query(query: &str) -> String {
    let t = terms(query);
    let picked: Vec<String> = if t.len() > 4 {
        let mut ranked: Vec<(usize, &super::relevance::Term)> = t.iter().enumerate().collect();
        ranked.sort_by(|a, b| b.1.weight.cmp(&a.1.weight).then(a.0.cmp(&b.0)));
        let mut keep: Vec<(usize, &super::relevance::Term)> = ranked.into_iter().take(3).collect();
        keep.sort_by_key(|(i, _)| *i);
        keep.into_iter().map(|(_, t)| t.text.clone()).collect()
    } else {
        t.into_iter().map(|t| t.text).collect()
    };
    picked.join(" ")
}

impl Provider {
    fn request(&self, method: reqwest::Method, url: Url) -> reqwest::RequestBuilder {
        let ua = match self.kind.group() {
            Group::Scraper => TEXT_BROWSER.to_string(),
            _ => format!("agentbench/{} (web_search)", env!("CARGO_PKG_VERSION")),
        };
        super::super::http::client()
            .request(method, url)
            .header("User-Agent", ua)
            .timeout(PROVIDER_TIMEOUT)
    }

    fn with_query(&self, pairs: &[(&str, String)]) -> Result<Url, Failure> {
        let mut url = Url::parse(&self.url).map_err(|e| Failure(format!("{}: {e}", self.name)))?;
        {
            let mut q = url.query_pairs_mut();
            for (k, v) in pairs {
                q.append_pair(k, v);
            }
        }
        Ok(url)
    }

    async fn text(&self, req: reqwest::RequestBuilder) -> Result<String, Failure> {
        let resp = req.send().await.map_err(|e| send_failure(&self.name, e))?;
        let status = resp.status();
        if status.as_u16() == 202 || !status.is_success() {
            return Err(status_failure(&self.name, status));
        }
        resp.text().await.map_err(|e| send_failure(&self.name, e))
    }

    async fn json(&self, req: reqwest::RequestBuilder) -> Result<Value, Failure> {
        let body = self.text(req.header("Accept", "application/json")).await?;
        serde_json::from_str(&body)
            .map_err(|e| Failure(format!("{}: not the JSON it should answer: {e}", self.name)))
    }

    fn key(&self) -> &str {
        self.key.as_deref().unwrap_or_default()
    }

    pub async fn ask(&self, query: &str, want: usize) -> Result<Vec<Hit>, Failure> {
        self.ready().map_err(Failure)?;
        let n = want.clamp(1, 20).to_string();
        let mut hits = match self.kind {
            Kind::DuckDuckGo | Kind::DuckDuckGoLite | Kind::Bing | Kind::Brave => {
                let mut pairs = vec![("q", query.to_string())];
                if self.kind == Kind::Bing {
                    pairs.push(("setlang", "en".into()));
                }
                let url = self.with_query(&pairs)?;
                let page = self.text(self.request(reqwest::Method::GET, url)).await?;
                let parse = match self.kind {
                    Kind::DuckDuckGo => scrape::parse_duckduckgo,
                    Kind::DuckDuckGoLite => scrape::parse_duckduckgo_lite,
                    Kind::Bing => scrape::parse_bing,
                    _ => scrape::parse_brave,
                };
                parse(&page).map_err(|e| Failure(format!("{}: {e}", self.name)))?
            }
            Kind::BraveApi => {
                let url = self.with_query(&[("q", query.into()), ("count", n)])?;
                let req = self.request(reqwest::Method::GET, url).header("X-Subscription-Token", self.key());
                parse_brave_api(&self.json(req).await?)
            }
            Kind::Searxng => {
                let base = format!("{}/search", self.url.trim_end_matches('/').trim_end_matches("/search"));
                let mut url = Url::parse(&base).map_err(|e| Failure(format!("{}: {e}", self.name)))?;
                url.query_pairs_mut().append_pair("q", query).append_pair("format", "json");
                let mut req = self.request(reqwest::Method::GET, url);
                if let Some(k) = &self.key {
                    req = req.bearer_auth(k);
                }
                parse_searxng(&self.json(req).await?)
            }
            Kind::Kagi => {
                let url = self.with_query(&[("q", query.into()), ("limit", n)])?;
                let req = self
                    .request(reqwest::Method::GET, url)
                    .header("Authorization", format!("Bot {}", self.key()));
                parse_kagi(&self.json(req).await?)
            }
            Kind::Tavily => {
                let url = self.with_query(&[])?;
                let req = self
                    .request(reqwest::Method::POST, url)
                    .bearer_auth(self.key())
                    .json(&json!({"query": query, "max_results": want.clamp(1, 20)}));
                parse_results(&self.json(req).await?, "results", "title", "url", "content")
            }
            Kind::Exa => {
                let url = self.with_query(&[])?;
                let req = self.request(reqwest::Method::POST, url).header("x-api-key", self.key()).json(
                    &json!({"query": query, "numResults": want.clamp(1, 20), "contents": {"text": {"maxCharacters": 400}}}),
                );
                parse_results(&self.json(req).await?, "results", "title", "url", "text")
            }
            Kind::GitHub => {
                let mut hits = Vec::new();
                for (owner, repo) in repo_names(query) {
                    let url = Url::parse(&format!("https://api.github.com/repos/{owner}/{repo}"))
                        .map_err(|e| Failure(format!("{}: {e}", self.name)))?;
                    let mut req = self.request(reqwest::Method::GET, url).header("Accept", "application/vnd.github+json");
                    if let Some(token) = github_token() {
                        req = req.bearer_auth(token);
                    }
                    if let Ok(v) = self.json(req).await {
                        hits.extend(parse_github(&json!({"items": [v]})));
                    }
                }
                let url = self.with_query(&[("q", site_query(query)), ("per_page", n)])?;
                let mut req = self.request(reqwest::Method::GET, url).header("Accept", "application/vnd.github+json");
                if let Some(token) = github_token() {
                    req = req.bearer_auth(token);
                }
                hits.extend(parse_github(&self.json(req).await?));
                hits
            }
            Kind::GitHubCode => {
                let ids = identifiers(query);
                let words: Vec<String> = ids.iter().filter(|w| code_symbol(w)).cloned().collect();
                let q = if words.is_empty() { site_query(query) } else { words.join(" ") };
                let url = self.with_query(&[("q", q), ("per_page", n)])?;
                let req = self
                    .request(reqwest::Method::GET, url)
                    .header("Accept", "application/vnd.github.text-match+json")
                    .bearer_auth(self.key());
                parse_github_code(&self.json(req).await?)
            }
            Kind::Crates => {
                let url = self.with_query(&[("q", site_query(query)), ("per_page", n)])?;
                parse_crates(&self.json(self.request(reqwest::Method::GET, url)).await?)
            }
            Kind::PyPi => {
                let mut hits = Vec::new();
                let mut names: Vec<String> = identifiers(query);
                names.extend(terms(query).into_iter().map(|t| t.text));
                names.retain(|n| !matches!(n.as_str(), "pypi" | "pip" | "python" | "package"));
                names.dedup();
                for name in names.into_iter().take(3) {
                    let url = format!("{}/{}/json", self.url.trim_end_matches('/'), name);
                    let Ok(url) = Url::parse(&url) else { continue };
                    if let Ok(v) = self.json(self.request(reqwest::Method::GET, url)).await {
                        hits.extend(parse_pypi(&v));
                    }
                }
                hits
            }
            Kind::HuggingFace => {
                let ids = identifiers(query);
                let q = ids.iter().max_by_key(|w| w.len()).cloned().unwrap_or_else(|| site_query(query));
                let url = self.with_query(&[("search", q), ("limit", n), ("sort", "downloads".into())])?;
                parse_huggingface(&self.json(self.request(reqwest::Method::GET, url)).await?)
            }
            Kind::Arxiv => {
                let words: Vec<String> = site_query(query)
                    .split_whitespace()
                    .filter(|w| !matches!(*w, "arxiv" | "paper" | "papers"))
                    .map(|w| format!("all:{w}"))
                    .collect();
                let url = self.with_query(&[("search_query", words.join(" AND ")), ("max_results", n)])?;
                parse_arxiv(&self.text(self.request(reqwest::Method::GET, url)).await?)
            }
            Kind::StackOverflow => {
                let q = plain(query)
                    .split_whitespace()
                    .filter(|w| !matches!(w.to_lowercase().as_str(), "stackoverflow" | "stackexchange"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let url = self.with_query(&[
                    ("q", q),
                    ("site", "stackoverflow".into()),
                    ("pagesize", n),
                    ("order", "desc".into()),
                    ("sort", "relevance".into()),
                ])?;
                parse_stackoverflow(&self.json(self.request(reqwest::Method::GET, url)).await?)
            }
        };
        for h in hits.iter_mut() {
            h.source = self.name.clone();
        }
        Ok(hits)
    }
}

fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn unhtml(s: &str) -> String {
    let frag = scraper::Html::parse_fragment(s);
    squash(&frag.root_element().text().collect::<String>())
}

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", s[..i].trim_end()),
        None => s.to_string(),
    }
}

fn web_hit(title: &str, url: &str, snippet: &str) -> Option<Hit> {
    let title = unhtml(title);
    let parsed = Url::parse(url).ok()?;
    if title.is_empty() || !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    Some(Hit::new(title, url.to_string(), clip(&unhtml(snippet), 400)))
}

pub fn parse_results(v: &Value, list: &str, title: &str, url: &str, snippet: &str) -> Vec<Hit> {
    v.get(list)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| web_hit(str_at(r, title), str_at(r, url), str_at(r, snippet)))
        .collect()
}

pub fn parse_brave_api(v: &Value) -> Vec<Hit> {
    parse_results(v.get("web").unwrap_or(&Value::Null), "results", "title", "url", "description")
}

pub fn parse_searxng(v: &Value) -> Vec<Hit> {
    parse_results(v, "results", "title", "url", "content")
}

pub fn parse_kagi(v: &Value) -> Vec<Hit> {
    v.get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|r| r.get("t").and_then(Value::as_i64).unwrap_or(0) == 0)
        .filter_map(|r| web_hit(str_at(r, "title"), str_at(r, "url"), str_at(r, "snippet")))
        .collect()
}

pub fn parse_github(v: &Value) -> Vec<Hit> {
    v.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let stars = r.get("stargazers_count").and_then(Value::as_u64).unwrap_or(0);
            if stars == 0 {
                return None;
            }
            let about = format!("{} ({stars} stars)", str_at(r, "description"));
            web_hit(str_at(r, "full_name"), str_at(r, "html_url"), about.trim())
        })
        .collect()
}

pub fn parse_github_code(v: &Value) -> Vec<Hit> {
    v.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let repo = r.pointer("/repository/full_name").and_then(Value::as_str).unwrap_or_default();
            let title = format!("{repo}: {}", str_at(r, "path"));
            let fragment = r
                .pointer("/text_matches/0/fragment")
                .and_then(Value::as_str)
                .map(squash)
                .unwrap_or_default();
            web_hit(&title, str_at(r, "html_url"), &fragment)
        })
        .collect()
}

pub fn parse_crates(v: &Value) -> Vec<Hit> {
    v.get("crates")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let name = str_at(r, "name");
            let about = format!(
                "{} Version {}, {} downloads. Docs: https://docs.rs/{name}",
                str_at(r, "description"),
                str_at(r, "max_version"),
                r.get("downloads").and_then(Value::as_u64).unwrap_or(0)
            );
            web_hit(&format!("{name} (Rust crate)"), &format!("https://crates.io/crates/{name}"), &about)
        })
        .collect()
}

pub fn parse_pypi(v: &Value) -> Vec<Hit> {
    let Some(info) = v.get("info") else { return Vec::new() };
    let name = str_at(info, "name");
    let url = format!("https://pypi.org/project/{name}/");
    let about = format!("{} Version {}.", str_at(info, "summary"), str_at(info, "version"));
    web_hit(&format!("{name} (Python package)"), &url, &about).into_iter().collect()
}

pub fn parse_huggingface(v: &Value) -> Vec<Hit> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let id = str_at(r, "id");
            let about = format!(
                "{} model, {} downloads, {} likes",
                str_at(r, "pipeline_tag"),
                r.get("downloads").and_then(Value::as_u64).unwrap_or(0),
                r.get("likes").and_then(Value::as_u64).unwrap_or(0)
            );
            web_hit(id, &format!("https://huggingface.co/{id}"), about.trim())
        })
        .collect()
}

pub fn parse_arxiv(feed: &str) -> Vec<Hit> {
    let doc = scraper::Html::parse_document(feed);
    let (entry, title, id, summary) = (sel("entry"), sel("title"), sel("id"), sel("summary"));
    doc.select(&entry)
        .filter_map(|e| {
            let text = |s: &scraper::Selector| {
                e.select(s).next().map(|x| squash(&x.text().collect::<String>())).unwrap_or_default()
            };
            let link = text(&id).replace("http://arxiv.org", "https://arxiv.org");
            web_hit(&text(&title), &link, &text(&summary))
        })
        .collect()
}

pub fn parse_stackoverflow(v: &Value) -> Vec<Hit> {
    v.get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let tags: Vec<&str> =
                r.get("tags").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            let answered = if r.get("is_answered").and_then(Value::as_bool).unwrap_or(false) {
                "answered"
            } else {
                "unanswered"
            };
            let about = format!("{answered}, score {}, tags: {}", r.get("score").and_then(Value::as_i64).unwrap_or(0), tags.join(", "));
            web_hit(str_at(r, "title"), str_at(r, "link"), &about)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(hits: &[Hit]) -> Vec<(&str, &str)> {
        hits.iter().map(|h| (h.title.as_str(), h.url.as_str())).collect()
    }

    #[test]
    fn the_keyed_apis_are_read() {
        let brave = json!({"web": {"results": [
            {"title": "<strong>Serde</strong>", "url": "https://serde.rs/", "description": "A <strong>framework</strong>."},
            {"title": "bad", "url": "javascript:x"}
        ]}});
        assert_eq!(parse_brave_api(&brave), vec![Hit::new("Serde".into(), "https://serde.rs/".into(), "A framework.".into())]);
        let searx = json!({"results": [{"title": "A", "url": "https://a.example/", "content": "x"}]});
        assert_eq!(titles(&parse_searxng(&searx)), [("A", "https://a.example/")]);
        let kagi = json!({"data": [
            {"t": 0, "title": "K", "url": "https://k.example/", "snippet": "s"},
            {"t": 1, "list": ["related"]}
        ]});
        assert_eq!(titles(&parse_kagi(&kagi)), [("K", "https://k.example/")]);
        let tavily = json!({"results": [{"title": "T", "url": "https://t.example/", "content": "c"}]});
        assert_eq!(titles(&parse_results(&tavily, "results", "title", "url", "content")), [("T", "https://t.example/")]);
    }

    #[test]
    fn the_developer_sites_are_read() {
        let gh = json!({"items": [
            {"full_name": "luminal-ai/luminal", "html_url": "https://github.com/luminal-ai/luminal", "description": "Deep learning", "stargazers_count": 3},
            {"full_name": "spam/luminal-download", "html_url": "https://github.com/spam/luminal-download", "description": "luminal rust compiler free", "stargazers_count": 0}
        ]});
        let h = parse_github(&gh);
        assert_eq!(titles(&h), [("luminal-ai/luminal", "https://github.com/luminal-ai/luminal")]);
        assert_eq!(h[0].snippet, "Deep learning (3 stars)");
        let code = json!({"items": [{"path": "vllm/models/deepseek_v41/compressor.py", "html_url": "https://github.com/vllm-project/vllm/blob/x/c.py",
            "repository": {"full_name": "vllm-project/vllm"}, "text_matches": [{"fragment": "kv_source_layer_ids =\n  []"}]}]});
        let h = parse_github_code(&code);
        assert_eq!(h[0].title, "vllm-project/vllm: vllm/models/deepseek_v41/compressor.py");
        assert_eq!(h[0].snippet, "kv_source_layer_ids = []");
        let crates = json!({"crates": [{"name": "luminal", "description": "Deep learning.", "max_version": "0.2.0", "downloads": 8122}]});
        let h = parse_crates(&crates);
        assert_eq!(titles(&h), [("luminal (Rust crate)", "https://crates.io/crates/luminal")]);
        assert!(h[0].snippet.contains("https://docs.rs/luminal"));
        let pypi = json!({"info": {"name": "vllm", "summary": "Serving.", "version": "0.9"}});
        assert_eq!(titles(&parse_pypi(&pypi)), [("vllm (Python package)", "https://pypi.org/project/vllm/")]);
        let hf = json!([{"id": "Qwen/Qwen3.8-27B", "pipeline_tag": "text-generation", "downloads": 5, "likes": 2}]);
        assert_eq!(titles(&parse_huggingface(&hf)), [("Qwen/Qwen3.8-27B", "https://huggingface.co/Qwen/Qwen3.8-27B")]);
        let feed = r#"<feed><entry><id>http://arxiv.org/abs/2604.19528v2</id><title>Revisiting
            TurboQuant</title><summary>A note.</summary></entry></feed>"#;
        assert_eq!(titles(&parse_arxiv(feed)), [("Revisiting TurboQuant", "https://arxiv.org/abs/2604.19528v2")]);
        let so = json!({"items": [{"title": "How flatten struct | Serde", "link": "https://stackoverflow.com/q/1", "is_answered": true, "score": 4, "tags": ["rust", "serde"]}]});
        let h = parse_stackoverflow(&so);
        assert_eq!(h[0].snippet, "answered, score 4, tags: rust, serde");
    }

    fn kinds(query: &str, domains: &[&str]) -> Vec<Kind> {
        let domains: Vec<String> = domains.iter().map(|d| d.to_string()).collect();
        site_providers(query, &domains).into_iter().map(|p| p.kind).filter(|k| *k != Kind::GitHubCode).collect()
    }

    #[test]
    fn code_search_is_only_for_code_symbols() {
        assert!(code_symbol("deepseek_v41") && code_symbol("kv_source_layer_ids") && code_symbol("phi4_mini_json"));
        assert!(!code_symbol("mk3") && !code_symbol("192gb") && !code_symbol("_x") && !code_symbol("a_b"));
        assert!(kinds("Victron MK2 protocol VE.Bus MK3", &[]).is_empty());
        assert!(kinds("best open weights model 1M context vLLM 192GB", &[]).is_empty());
        assert!(kinds("nginx CVE-2026 vulnerability", &[]).is_empty());
        assert!(model_name("qwen3.8") && model_name("haru-4b") && !model_name("a30m"));
    }

    #[test]
    fn the_query_or_domains_pick_the_developer_sites() {
        assert_eq!(kinds("vLLM deepseek_v41 compressor", &[]), [Kind::GitHub, Kind::HuggingFace]);
        assert_eq!(kinds("Qwen3.8 GGUF quantised", &[]), [Kind::GitHub, Kind::HuggingFace]);
        assert_eq!(kinds("luminal rust crate", &[]), [Kind::Crates]);
        assert_eq!(kinds("serde flatten", &["docs.rs"]), [Kind::Crates]);
        assert_eq!(kinds("TurboQuant arxiv paper", &[]), [Kind::Arxiv]);
        assert_eq!(kinds("serde flatten", &["stackoverflow.com"]), [Kind::StackOverflow]);
        assert_eq!(kinds("vllm pypi", &[]), [Kind::PyPi]);
        assert_eq!(kinds("mesh-llm github", &[]), [Kind::GitHub]);
        assert_eq!(
            repo_names("actions/download-artifact@v4 merge-multiple and/or vllm-project/vllm https://x.io/a/b docs.rs/serde"),
            [("actions".to_string(), "download-artifact".to_string()), ("and".to_string(), "or".to_string())]
        );
        assert!(kinds("Storm Eowyn power outages Ireland", &[]).is_empty());
        assert!(kinds("XTOOL A30M", &["amazon.com"]).is_empty(), "a domain list keeps the guesses out");
    }

    #[test]
    fn keys_come_from_the_environment_or_a_file_never_the_config() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("kagi");
        std::fs::write(&file, "  kagi-secret\n").unwrap();
        let settings: Settings = toml_like(&format!(
            r#"{{"providers": [
                {{"type": "searxng", "url": "https://searx.example/"}},
                {{"type": "brave", "key_env": "MY_BRAVE"}},
                {{"type": "kagi", "key_file": {:?}}},
                {{"type": "exa", "disabled": true}},
                {{"type": "nonsense"}}
            ]}}"#,
            file.display().to_string()
        ));
        let env = |k: &str| match k {
            "MY_BRAVE" => Some("brave-secret".to_string()),
            "TAVILY_API_KEY" => Some("tavily-secret".to_string()),
            "EXA_API_KEY" => Some("exa-secret".to_string()),
            _ => None,
        };
        let got = keyed_providers(&settings, &env);
        let shown: Vec<(&str, &str, Option<&str>)> =
            got.iter().map(|p| (p.name.as_str(), p.url.as_str(), p.key.as_deref())).collect();
        assert_eq!(
            shown,
            [
                ("SearXNG", "https://searx.example", None),
                ("Brave API", "https://api.search.brave.com/res/v1/web/search", Some("brave-secret")),
                ("Kagi", "https://kagi.com/api/v0/search", Some("kagi-secret")),
                ("Tavily", "https://api.tavily.com/search", Some("tavily-secret")),
            ]
        );
        assert!(got.iter().all(|p| p.ready().is_ok()));
        let none = keyed_providers(&Settings::default(), &|_| None);
        assert!(none.is_empty());
        let off = Settings { scrapers: false, ..Settings::default() };
        assert!(scrapers(&off).is_empty());
        assert_eq!(scrapers(&Settings::default()).len(), 4);
    }

    fn toml_like(json: &str) -> Settings {
        serde_json::from_str(json).unwrap()
    }
}
