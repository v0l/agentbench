use super::providers::{self, Group, Kind, Provider, Settings};
use super::relevance::{Gate, Score, Variant, variants};
use super::stats::{Outcome, Stats};
use super::{Hit, filter_domains};
use futures_util::future::join_all;
use std::collections::HashSet;
use std::sync::RwLock;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub keyed: Vec<Provider>,
    pub sites: Vec<Provider>,
    pub scrapers: Vec<Provider>,
    pub deadline: Duration,
}

static SETTINGS: RwLock<Option<Settings>> = RwLock::new(None);

pub fn configure(settings: Settings) {
    *SETTINGS.write().unwrap_or_else(|e| e.into_inner()) = Some(settings);
}

pub fn settings() -> Settings {
    SETTINGS.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default()
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

impl Plan {
    pub fn for_query(settings: &Settings, query: &str, domains: &[String]) -> Plan {
        Plan {
            keyed: providers::keyed_providers(settings, &env),
            sites: if settings.sites { providers::site_providers(query, domains) } else { Vec::new() },
            scrapers: providers::scrapers(settings),
            deadline: Duration::from_secs(settings.deadline_secs.clamp(5, 120)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    pub provider: String,
    pub query: String,
    pub outcome: Outcome,
    pub kept: usize,
    pub dropped: usize,
    pub error: String,
}

#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub hits: Vec<Hit>,
    pub scores: Vec<Score>,
    pub answered: Option<Variant>,
    pub attempts: Vec<Attempt>,
    pub out_of_time: bool,
}

impl Answer {
    pub fn all_failed(&self) -> bool {
        !self.attempts.is_empty() && self.attempts.iter().all(|a| a.outcome == Outcome::Failed)
    }
}

fn url_key(url: &str) -> String {
    let u = url.split('#').next().unwrap_or(url);
    let u = u.trim_start_matches("https://").trim_start_matches("http://");
    let u = u.strip_prefix("www.").unwrap_or(u);
    u.trim_end_matches('/').to_lowercase()
}

fn with_sites(query: &str, domains: &[String]) -> String {
    let keep: Vec<&str> =
        domains.iter().map(|d| d.trim()).filter(|d| !d.is_empty() && !d.starts_with('-')).collect();
    match keep.as_slice() {
        [one] => format!("{query} site:{one}"),
        _ => query.to_string(),
    }
}

struct Run<'a> {
    gate: Gate,
    domains: &'a [String],
    stats: &'a Stats,
    found: Vec<(Score, usize, Hit)>,
    seen: HashSet<String>,
    attempts: Vec<Attempt>,
    failed: HashSet<String>,
    web_found: bool,
    named: Vec<String>,
}

impl Run<'_> {
    fn absorb(&mut self, p: &Provider, query: &str, result: Result<Vec<Hit>, String>, took: Duration) -> bool {
        let rank = match p.kind.group() {
            Group::Keyed => 0,
            Group::Scraper => 1,
            Group::Site => 2,
        };
        let (outcome, kept, dropped, error) = match result {
            Err(e) => {
                self.failed.insert(p.name.clone());
                (Outcome::Failed, 0, 0, e)
            }
            Ok(hits) => {
                let hits = filter_domains(hits, self.domains);
                let total = hits.len();
                let mut kept = 0;
                for h in hits {
                    let score = self.gate.score(&h);
                    let key = url_key(&h.url);
                    if !self.gate.passes(&score) && !self.named.contains(&key) {
                        continue;
                    }
                    kept += 1;
                    if self.seen.insert(key) {
                        self.found.push((score, rank, h));
                    }
                }
                let outcome = match (total, kept) {
                    (0, _) => Outcome::Empty,
                    (_, 0) => Outcome::Junk,
                    _ => Outcome::Ok,
                };
                (outcome, kept, total - kept, String::new())
            }
        };
        let short = error.strip_prefix(&format!("{}: ", p.name)).unwrap_or(&error).to_string();
        self.stats.record(&p.name, outcome, took, &short);
        if kept > 0 && p.kind.group() != Group::Site {
            self.web_found = true;
        }
        self.attempts.push(Attempt {
            provider: p.name.clone(),
            query: query.to_string(),
            outcome,
            kept,
            dropped,
            error,
        });
        kept > 0
    }
}

async fn timed(p: &Provider, query: &str, want: usize, left: Duration) -> (Result<Vec<Hit>, String>, Duration) {
    let start = Instant::now();
    let r = match tokio::time::timeout(left, p.ask(query, want)).await {
        Ok(r) => r.map_err(|f| f.0),
        Err(_) => Err(format!("{}: timed out", p.name)),
    };
    (r, start.elapsed())
}

pub async fn run(plan: &Plan, query: &str, domains: &[String], want: usize, stats: &Stats) -> Answer {
    let start = Instant::now();
    let left = || plan.deadline.saturating_sub(start.elapsed());
    let mut run = Run {
        gate: Gate::new(query),
        domains,
        stats,
        found: Vec::new(),
        seen: HashSet::new(),
        attempts: Vec::new(),
        failed: HashSet::new(),
        web_found: false,
        named: providers::repo_names(query).into_iter().map(|(o, r)| format!("github.com/{o}/{r}").to_lowercase()).collect(),
    };
    let mut answered = None;
    let mut out_of_time = false;
    let ask_web = want.max(10);
    for (i, v) in variants(query).into_iter().enumerate() {
        if left().is_zero() {
            out_of_time = true;
            break;
        }
        let q = with_sites(&v.query, domains);
        let mut first: Vec<&Provider> =
            plan.keyed.iter().filter(|p| !run.failed.contains(&p.name)).collect();
        if i == 0 {
            first.extend(plan.sites.iter());
        }
        let results = join_all(first.iter().map(|p| {
            let q = if p.kind.group() == Group::Site { query.to_string() } else { q.clone() };
            async move { (q.clone(), timed(p, &q, ask_web, left()).await) }
        }))
        .await;
        for (p, (asked, (r, took))) in first.iter().zip(results) {
            run.absorb(p, &asked, r, took);
        }
        if !run.web_found {
            let mut duckduckgo_answered = false;
            for p in &plan.scrapers {
                if run.failed.contains(&p.name) {
                    continue;
                }
                if p.kind == Kind::DuckDuckGoLite && duckduckgo_answered {
                    continue;
                }
                if left().is_zero() {
                    out_of_time = true;
                    break;
                }
                let (r, took) = timed(p, &q, ask_web, left()).await;
                if p.kind == Kind::DuckDuckGo && r.is_ok() {
                    duckduckgo_answered = true;
                }
                if run.absorb(p, &q, r, took) {
                    break;
                }
            }
        }
        if run.web_found {
            answered = Some(v);
            break;
        }
    }
    if answered.is_none() && !run.found.is_empty() {
        answered = variants(query).into_iter().next();
    }
    let mut found = run.found;
    found.sort_by(|a, b| b.0.matched.cmp(&a.0.matched).then(a.1.cmp(&b.1)));
    let (scores, hits) = found.into_iter().take(want).map(|(s, _, h)| (s, h)).unzip();
    Answer { hits, scores, answered, attempts: run.attempts, out_of_time }
}

fn describe(a: &Attempt) -> String {
    match a.outcome {
        Outcome::Failed => a.error.clone(),
        Outcome::Empty => format!("{}: no results", a.provider),
        Outcome::Junk => format!("{}: {} results, none about the query", a.provider, a.dropped),
        Outcome::Ok if a.dropped > 0 => {
            format!("{}: {} relevant, {} unrelated dropped", a.provider, a.kept, a.dropped)
        }
        Outcome::Ok => format!("{}: {} relevant", a.provider, a.kept),
    }
}

fn tried(answer: &Answer) -> String {
    let mut seen: Vec<String> = Vec::new();
    let mut lines = Vec::new();
    for a in &answer.attempts {
        let line = if a.outcome == Outcome::Failed { describe(a) } else { format!("{} for {:?}", describe(a), a.query) };
        if !seen.contains(&line) {
            seen.push(line.clone());
            lines.push(line);
        }
    }
    if answer.out_of_time {
        lines.push("ran out of time before every engine was asked".into());
    }
    lines.join("; ")
}

pub fn format(query: &str, answer: &Answer) -> String {
    if answer.hits.is_empty() {
        let mut out = format!("no relevant results for {query:?}.");
        if !answer.attempts.is_empty() {
            out.push_str(&format!("\nTried: {}.", tried(answer)));
        }
        out.push_str("\nTry other words, fewer filters, or web_fetch a site you know has the answer.");
        return out;
    }
    let mut out = String::new();
    for (i, h) in answer.hits.iter().enumerate() {
        out.push_str(&format!("{}. {} [{}]\n   {}\n", i + 1, h.title, h.source, h.url));
        if !h.snippet.is_empty() {
            out.push_str(&format!("   {}\n", h.snippet));
        }
    }
    if let Some(v) = &answer.answered
        && v.query != query
    {
        out.push_str(&format!("\nAnswered for {} {:?}, as {query:?} found nothing relevant.", v.label, v.query));
    }
    let failures: Vec<String> = answer
        .attempts
        .iter()
        .filter(|a| a.outcome == Outcome::Failed)
        .map(|a| a.error.clone())
        .collect();
    let dropped: usize = answer.attempts.iter().map(|a| a.dropped).sum();
    if dropped > 0 {
        out.push_str(&format!("\nDropped {dropped} results unrelated to the query."));
    }
    if !failures.is_empty() {
        out.push_str(&format!("\nNot answering: {}.", failures.join("; ")));
    }
    out.push_str("\nRead a result in full with web_fetch.");
    out
}

pub fn error(query: &str, answer: &Answer) -> String {
    format!("every search engine failed for {query:?}: {}", tried(answer))
}

pub const AUDIT_QUERIES: [&str; 7] = [
    "TurboQuant KV cache quantization",
    "luminal Rust ML compiler",
    "vLLM deepseek_v41 compressor",
    "XTOOL A30M VCI",
    "RIPE geofeed",
    "Mirage persistent kernel",
    "Allstric OBD2",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub name: String,
    pub group: Group,
    pub kind: Kind,
    pub problem: String,
}

pub fn listed(settings: &Settings) -> Vec<Listed> {
    let mut all: Vec<Provider> = providers::keyed_providers(settings, &env);
    for kind in Kind::KEYED {
        if !all.iter().any(|p| p.kind == kind) && kind != Kind::Searxng {
            all.push(Provider::new(kind));
        }
    }
    if settings.sites {
        for kind in [Kind::GitHub, Kind::HuggingFace, Kind::Crates, Kind::PyPi, Kind::Arxiv, Kind::StackOverflow] {
            all.push(Provider::new(kind));
        }
        all.push(Provider { key: providers::github_token(), key_hint: "gh auth login".into(), ..Provider::new(Kind::GitHubCode) });
    }
    all.extend(providers::scrapers(settings));
    all.into_iter()
        .map(|p| Listed {
            group: p.kind.group(),
            kind: p.kind,
            problem: p.ready().err().unwrap_or_default(),
            name: p.name,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProbeRow {
    pub provider: String,
    pub query: String,
    pub results: usize,
    pub relevant: usize,
    pub best: f32,
    pub ms: u64,
    pub error: String,
}

pub async fn probe(settings: &Settings, queries: &[String], stats: &Stats) -> Vec<ProbeRow> {
    let mut all: Vec<Provider> = providers::keyed_providers(settings, &env);
    if settings.sites {
        for kind in [Kind::GitHub, Kind::HuggingFace, Kind::Arxiv, Kind::StackOverflow] {
            all.push(Provider::new(kind));
        }
        if let Some(token) = providers::github_token() {
            all.push(Provider { key: Some(token), ..Provider::new(Kind::GitHubCode) });
        }
    }
    all.extend(providers::scrapers(settings));
    probe_with(&all, queries, stats).await
}

pub async fn probe_with(all: &[Provider], queries: &[String], stats: &Stats) -> Vec<ProbeRow> {
    let per = join_all(all.iter().map(|p| async move {
        let mut rows = Vec::new();
        for q in queries {
            let gate = Gate::new(q);
            let start = Instant::now();
            let r = match tokio::time::timeout(providers::PROVIDER_TIMEOUT, p.ask(q, 10)).await {
                Ok(r) => r.map_err(|f| f.0),
                Err(_) => Err(format!("{}: timed out", p.name)),
            };
            let took = start.elapsed();
            let row = match r {
                Ok(hits) => {
                    let scores: Vec<Score> = hits.iter().map(|h| gate.score(h)).collect();
                    let relevant = scores.iter().filter(|s| gate.passes(s)).count();
                    let outcome = match (hits.len(), relevant) {
                        (0, _) => Outcome::Empty,
                        (_, 0) => Outcome::Junk,
                        _ => Outcome::Ok,
                    };
                    stats.record(&p.name, outcome, took, "");
                    ProbeRow {
                        provider: p.name.clone(),
                        query: q.clone(),
                        results: hits.len(),
                        relevant,
                        best: scores.iter().map(Score::fraction).fold(0.0, f32::max),
                        ms: took.as_millis() as u64,
                        error: String::new(),
                    }
                }
                Err(e) => {
                    let short = e
                        .strip_prefix(&format!("{}: ", p.name))
                        .or_else(|| e.strip_prefix(&format!("{} ", p.name)))
                        .unwrap_or(&e)
                        .to_string();
                    if p.ready().is_ok() {
                        stats.record(&p.name, Outcome::Failed, took, &short);
                    }
                    ProbeRow {
                        provider: p.name.clone(),
                        query: q.clone(),
                        results: 0,
                        relevant: 0,
                        best: 0.0,
                        ms: took.as_millis() as u64,
                        error: short,
                    }
                }
            };
            rows.push(row);
            if p.ready().is_err() {
                break;
            }
        }
        rows
    }))
    .await;
    per.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::providers::Kind;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Routes = HashMap<String, (u16, String)>;

    async fn serve(routes: Routes) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { return };
                let routes = routes.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    log.lock().unwrap().push(path.clone());
                    let (code, body) = routes.get(&path).cloned().unwrap_or((404, String::new()));
                    let head = format!(
                        "HTTP/1.1 {code} X\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(body.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), asked)
    }

    fn q(path: &str, query: &str) -> String {
        let mut u = url::Url::parse("http://x/").unwrap();
        u.set_path(path);
        u.query_pairs_mut().append_pair("q", query);
        format!("{}?{}", u.path(), u.query().unwrap())
    }

    fn ddg(results: &[(&str, &str, &str)]) -> String {
        let mut page = String::from("<html><body>");
        for (title, url, snippet) in results {
            page.push_str(&format!(
                r#"<div class="result"><a class="result__a" href="{url}">{title}</a><a class="result__snippet">{snippet}</a></div>"#
            ));
        }
        page + "</body></html>"
    }

    fn provider(name: &str, kind: Kind, url: String) -> Provider {
        Provider { name: name.into(), ..Provider::at(kind, url) }
    }

    fn plan(keyed: Vec<Provider>, scrapers: Vec<Provider>) -> Plan {
        Plan { keyed, sites: Vec::new(), scrapers, deadline: Duration::from_secs(20) }
    }

    const LONG: &str = "vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids";

    fn junk() -> String {
        ddg(&[
            ("Irish Independent", "https://www.independent.ie/", "News from Ireland."),
            ("The Irish Times", "https://www.irishtimes.com/", "Breaking news."),
            ("vLLM", "https://vllm.ai/", "Fast LLM serving."),
        ])
    }

    fn good() -> String {
        ddg(&[
            (
                "vllm/models/deepseek_v41/compressor.py at main",
                "https://github.com/vllm-project/vllm/blob/main/vllm/models/deepseek_v41/compressor.py",
                "kv_source_layer_ids",
            ),
            ("The Irish Times", "https://www.irishtimes.com/", "Breaking news."),
        ])
    }

    #[tokio::test]
    async fn junk_from_every_engine_becomes_an_honest_empty_answer() {
        let mut routes = Routes::new();
        for v in variants(LONG) {
            routes.insert(q("/a", &v.query), (200, junk()));
            routes.insert(q("/b", &v.query), (200, junk()));
        }
        let (site, _) = serve(routes).await;
        let p = plan(
            vec![],
            vec![provider("A", Kind::DuckDuckGo, format!("{site}/a")), provider("B", Kind::DuckDuckGo, format!("{site}/b"))],
        );
        let stats = Stats::default();
        let answer = run(&p, LONG, &[], 8, &stats).await;
        assert!(answer.hits.is_empty());
        let text = format(LONG, &answer);
        assert!(text.starts_with(&format!("no relevant results for {LONG:?}.\nTried: A: 3 results, none about the query for {LONG:?}")), "{text}");
        assert!(!text.contains("Irish"), "{text}");
        assert!(text.contains("for \"vllm deepseek_v41 compressor kv_source_layer_ids\""), "{text}");
        assert_eq!(stats.snapshot()["A"].junk, 3);
        assert_eq!(stats.snapshot()["B"].junk, 3);
    }

    #[tokio::test]
    async fn a_shorter_query_answers_when_the_long_one_gets_junk() {
        let short = &variants(LONG)[1].query;
        let mut routes = Routes::new();
        routes.insert(q("/a", LONG), (200, junk()));
        routes.insert(q("/a", short), (200, good()));
        let (site, asked) = serve(routes).await;
        let p = plan(vec![], vec![provider("A", Kind::DuckDuckGo, format!("{site}/a"))]);
        let answer = run(&p, LONG, &[], 8, &Stats::default()).await;
        let text = format(LONG, &answer);
        assert!(text.starts_with("1. vllm/models/deepseek_v41/compressor.py at main [A]\n"), "{text}");
        assert!(!text.contains("Irish"), "{text}");
        assert!(
            text.contains(&format!("Answered for a shorter query {short:?}, as {LONG:?} found nothing relevant.")),
            "{text}"
        );
        assert!(text.contains("Dropped 4 results unrelated to the query."), "{text}");
        assert_eq!(asked.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn keyed_providers_go_first_and_the_scrapers_wait() {
        let mut routes = Routes::new();
        routes.insert("/searx/search?q=rust+serde&format=json".into(), (200, serde_json::json!({"results": [
            {"title": "Serde, a Rust framework", "url": "https://serde.rs/", "content": "serialize"},
            {"title": "Unrelated shop", "url": "https://shop.example/", "content": "buy"}
        ]}).to_string()));
        let (site, asked) = serve(routes).await;
        let p = plan(
            vec![provider("Searx", Kind::Searxng, format!("{site}/searx")), provider("Brave API", Kind::BraveApi, format!("{site}/brave"))],
            vec![provider("A", Kind::DuckDuckGo, format!("{site}/a"))],
        );
        let answer = run(&p, "rust serde", &[], 8, &Stats::default()).await;
        let text = format("rust serde", &answer);
        assert!(text.starts_with("1. Serde, a Rust framework [Searx]\n   https://serde.rs/\n"), "{text}");
        assert!(!text.contains("shop"), "{text}");
        assert!(text.contains("Not answering: Brave API needs a key: set BRAVE_SEARCH_API_KEY."), "{text}");
        assert!(asked.lock().unwrap().iter().all(|p| !p.starts_with("/a")), "the scraper was not asked");
    }

    #[tokio::test]
    async fn a_repository_the_query_names_is_kept_without_the_other_words() {
        let hit = serde_json::json!({"results": [
            {"title": "actions/download-artifact", "url": "https://github.com/actions/download-artifact", "content": ""},
            {"title": "someone/else", "url": "https://github.com/someone/else", "content": ""}
        ]});
        let mut routes = Routes::new();
        let query = "actions/download-artifact v4 merge-multiple overwritten";
        routes.insert(format!("/k/search?{}&format=json", q("/", query).split_once('?').unwrap().1), (200, hit.to_string()));
        let (site, _) = serve(routes).await;
        let p = plan(vec![provider("K", Kind::Searxng, format!("{site}/k"))], vec![]);
        let answer = run(&p, query, &[], 8, &Stats::default()).await;
        let urls: Vec<&str> = answer.hits.iter().map(|h| h.url.as_str()).collect();
        assert_eq!(urls, ["https://github.com/actions/download-artifact"]);
    }

    #[tokio::test]
    async fn the_test_search_scores_each_provider_per_query() {
        let mut routes = Routes::new();
        routes.insert(q("/a", "XTOOL A30M VCI"), (200, ddg(&[
            ("XTOOL A30M VCI review", "https://x.example/a30m", ""),
            ("xTool laser cutters", "https://www.xtool.com/", ""),
        ])));
        routes.insert(q("/a", "RIPE geofeed"), (200, ddg(&[("Google Maps help", "https://support.google.com/", "")])));
        let (site, _) = serve(routes).await;
        let all = vec![
            provider("A", Kind::DuckDuckGo, format!("{site}/a")),
            Provider::new(Kind::BraveApi),
        ];
        let queries = vec!["XTOOL A30M VCI".to_string(), "RIPE geofeed".to_string()];
        let rows = probe_with(&all, &queries, &Stats::default()).await;
        let shown: Vec<(&str, &str, usize, usize, &str)> = rows
            .iter()
            .map(|r| (r.provider.as_str(), r.query.as_str(), r.results, r.relevant, r.error.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("A", "XTOOL A30M VCI", 2, 1, ""),
                ("A", "RIPE geofeed", 1, 0, ""),
                ("Brave API", "XTOOL A30M VCI", 0, 0, "needs a key: set BRAVE_SEARCH_API_KEY"),
            ]
        );
        assert_eq!(rows[0].best, 1.0);
        let names: Vec<String> = listed(&Settings::default()).into_iter().map(|l| l.name).collect();
        assert!(names.starts_with(&["Brave API".into(), "Kagi".into(), "Tavily".into(), "Exa".into(), "GitHub".into()]), "{names:?}");
        assert!(names.ends_with(&["DuckDuckGo".into(), "DuckDuckGo lite".into(), "Bing".into(), "Brave".into()]), "{names:?}");
    }

    #[tokio::test]
    #[ignore = "reaches the internet; WEB_AUDIT_QUERIES names a jsonl file of {query, domains}"]
    async fn live_audit() {
        let file = std::env::var("WEB_AUDIT_QUERIES").expect("WEB_AUDIT_QUERIES");
        let settings = settings();
        let stats = Stats::default();
        for line in std::fs::read_to_string(file).unwrap().lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            let query = v["query"].as_str().unwrap();
            let domains: Vec<String> = v["domains"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d.as_str().map(str::to_string))
                .collect();
            let plan = Plan::for_query(&settings, query, &domains);
            let start = std::time::Instant::now();
            let answer = run(&plan, query, &domains, 8, &stats).await;
            let hits: Vec<serde_json::Value> = answer
                .hits
                .iter()
                .zip(&answer.scores)
                .map(|(h, s)| serde_json::json!({"title": h.title, "url": h.url, "source": h.source, "score": s.fraction()}))
                .collect();
            println!(
                "AUDIT {}",
                serde_json::json!({
                    "query": query,
                    "domains": domains,
                    "hits": hits,
                    "variant": answer.answered.as_ref().map(|v| v.query.clone()),
                    "tried": tried(&answer),
                    "ms": start.elapsed().as_millis() as u64,
                })
            );
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
        for (name, c) in stats.snapshot() {
            println!("STATS {name}: ok {} junk {} empty {} failed {} avg {} ms {}", c.ok, c.junk, c.empty, c.failed, c.avg_ms(), c.last_error);
        }
    }

    #[tokio::test]
    async fn the_same_page_from_two_providers_is_listed_once() {
        let json = |url: &str| {
            serde_json::json!({"results": [{"title": "Serde rust", "url": url, "content": ""}]}).to_string()
        };
        let mut routes = Routes::new();
        routes.insert("/k/search?q=serde+rust&format=json".into(), (200, json("https://serde.rs/")));
        routes.insert("/s/search?q=serde+rust&format=json".into(), (200, json("https://www.serde.rs")));
        let (site, _) = serve(routes).await;
        let p = plan(
            vec![provider("K", Kind::Searxng, format!("{site}/k")), provider("S", Kind::Searxng, format!("{site}/s"))],
            vec![],
        );
        let answer = run(&p, "serde rust", &[], 8, &Stats::default()).await;
        assert_eq!(answer.hits.len(), 1);
        assert_eq!(answer.attempts.len(), 2);
        assert_eq!(url_key("https://www.serde.rs"), url_key("http://serde.rs/#top"));
    }
}
