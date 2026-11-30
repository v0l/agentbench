use super::{Hit, sel, squash};
use scraper::Html;
use url::Url;

pub const DUCKDUCKGO_URL: &str = "https://html.duckduckgo.com/html/";
pub const DUCKDUCKGO_LITE_URL: &str = "https://lite.duckduckgo.com/lite/";
pub const BING_URL: &str = "https://www.bing.com/search";
pub const BRAVE_URL: &str = "https://search.brave.com/search";

fn result_url(href: &str) -> Option<String> {
    let link = Url::parse(DUCKDUCKGO_URL).ok()?.join(href).ok()?;
    let target = link
        .query_pairs()
        .find(|(k, _)| k == "uddg")
        .map(|(_, v)| Url::parse(&v))
        .unwrap_or(Ok(link))
        .ok()?;
    let ad = target.host_str().is_some_and(|h| h.ends_with("duckduckgo.com"))
        && target.path().starts_with("/y.js");
    (matches!(target.scheme(), "http" | "https") && !ad).then(|| target.to_string())
}

fn duckduckgo_check(doc: &Html) -> Result<(), String> {
    if doc.select(&sel(".anomaly-modal__box, #challenge-form")).next().is_some() {
        return Err("bot check".into());
    }
    Ok(())
}

pub fn parse_duckduckgo(page: &str) -> Result<Vec<Hit>, String> {
    let doc = Html::parse_document(page);
    duckduckgo_check(&doc)?;
    let (result, link, snippet) = (sel(".result"), sel(".result__a"), sel(".result__snippet"));
    let mut hits = Vec::new();
    for r in doc.select(&result) {
        if r.value().classes().any(|c| c == "result--ad") {
            continue;
        }
        let Some(a) = r.select(&link).next() else { continue };
        let title = squash(&a.text().collect::<String>());
        let Some(url) = a.value().attr("href").and_then(result_url) else { continue };
        if title.is_empty() {
            continue;
        }
        let snippet = r.select(&snippet).next().map(|s| squash(&s.text().collect::<String>()));
        hits.push(Hit::new(title, url, snippet.unwrap_or_default()));
    }
    Ok(hits)
}

pub fn parse_duckduckgo_lite(page: &str) -> Result<Vec<Hit>, String> {
    let doc = Html::parse_document(page);
    duckduckgo_check(&doc)?;
    let (row, link, snippet) = (sel("tr"), sel("a.result-link"), sel("td.result-snippet"));
    let mut hits: Vec<Hit> = Vec::new();
    let mut open = false;
    for r in doc.select(&row) {
        if r.value().classes().any(|c| c.starts_with("result-sponsored")) {
            open = false;
            continue;
        }
        if let Some(a) = r.select(&link).next() {
            let title = squash(&a.text().collect::<String>());
            open = false;
            if let Some(url) = a.value().attr("href").and_then(result_url)
                && !title.is_empty()
            {
                hits.push(Hit::new(title, url, String::new()));
                open = true;
            }
        } else if let Some(s) = r.select(&snippet).next()
            && open
            && let Some(last) = hits.last_mut()
        {
            last.snippet = squash(&s.text().collect::<String>());
            open = false;
        }
    }
    Ok(hits)
}

fn bing_target(href: &str) -> Option<String> {
    use base64::Engine;
    let link = Url::parse(href).ok()?;
    let Some((_, encoded)) = link.query_pairs().find(|(k, _)| k == "u") else {
        return matches!(link.scheme(), "http" | "https").then(|| link.to_string());
    };
    let raw = encoded.strip_prefix("a1")?;
    let bytes =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(raw.trim_end_matches('=')).ok()?;
    let target = Url::parse(&String::from_utf8(bytes).ok()?).ok()?;
    matches!(target.scheme(), "http" | "https").then(|| target.to_string())
}

pub fn parse_bing(page: &str) -> Result<Vec<Hit>, String> {
    let doc = Html::parse_document(page);
    let (result, link, snippet) =
        (sel("li.b_algo"), sel("h2 a"), sel(".b_caption p, p.b_lineclamp2, .b_algoSlug"));
    let mut hits = Vec::new();
    for r in doc.select(&result) {
        let Some(a) = r.select(&link).next() else { continue };
        let title = squash(&a.text().collect::<String>());
        let Some(url) = a.value().attr("href").and_then(bing_target) else { continue };
        if title.is_empty() {
            continue;
        }
        let text = r
            .select(&snippet)
            .next()
            .map(|s| squash(&s.text().collect::<String>()))
            .unwrap_or_default();
        let text = text.strip_suffix("Read more").unwrap_or(&text).trim().to_string();
        hits.push(Hit::new(title, url, text));
    }
    Ok(hits)
}

pub fn parse_brave(page: &str) -> Result<Vec<Hit>, String> {
    let doc = Html::parse_document(page);
    let (result, link, title, snippet) = (
        sel(r#".snippet[data-type="web"]"#),
        sel(".result-content > a[href]"),
        sel(".title"),
        sel(".generic-snippet .content"),
    );
    let mut hits = Vec::new();
    for r in doc.select(&result) {
        let Some(a) = r.select(&link).next() else { continue };
        let Some(url) = a
            .value()
            .attr("href")
            .filter(|h| h.starts_with("http://") || h.starts_with("https://"))
            .map(str::to_string)
        else {
            continue;
        };
        let name = a
            .select(&title)
            .next()
            .map(|t| squash(&t.text().collect::<String>()))
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let text = r.select(&snippet).next().map(|s| squash(&s.text().collect::<String>()));
        hits.push(Hit::new(name, url, text.unwrap_or_default()));
    }
    Ok(hits)
}
