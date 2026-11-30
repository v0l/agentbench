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
                    if !self.gate.passes(&score) {
                        continue;
                    }
                    kept += 1;
                    if self.seen.insert(url_key(&h.url)) {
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
