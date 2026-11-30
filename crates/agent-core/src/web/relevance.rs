use super::Hit;

const STOPWORDS: &[&str] = &[
    "a", "about", "after", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been",
    "before", "best", "between", "but", "by", "can", "could", "do", "does", "doing", "each",
    "example", "examples", "for", "from", "get", "guide", "has", "have", "how", "i", "if", "in",
    "into", "is", "it", "its", "like", "me", "more", "most", "my", "new", "not", "of", "on",
    "one", "or", "other", "our", "out", "over", "should", "so", "some", "such", "than", "that",
    "the", "their", "them", "then", "there", "these", "they", "this", "those", "to", "too",
    "under", "up", "use", "used", "using", "vs", "was", "way", "we", "were", "what", "when",
    "where", "which", "while", "who", "why", "will", "with", "without", "would", "you", "your",
    "and/or", "via", "per", "versus", "does", "did", "done", "whether", "any", "much", "many",
];

const OPERATORS: &[&str] = &["or", "and", "not"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Weight {
    Word = 1,
    Caps = 2,
    Identifier = 3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Term {
    pub text: String,
    pub weight: Weight,
}

impl Term {
    fn squashed(&self) -> String {
        squash_word(&self.text)
    }
}

fn squash_word(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn stem(word: &str) -> &str {
    if word.chars().count() > 3 && word.ends_with('s') && !word.ends_with("ss") {
        &word[..word.len() - 1]
    } else {
        word
    }
}

fn is_year(s: &str) -> bool {
    s.len() == 4 && s.chars().all(|c| c.is_ascii_digit()) && matches!(&s[..2], "19" | "20")
}

fn weigh(raw: &str) -> Option<Weight> {
    let letters = raw.chars().filter(|c| c.is_alphabetic()).count();
    let digits = raw.chars().filter(|c| c.is_ascii_digit()).count();
    if letters == 0 && (digits < 3 || is_year(raw)) {
        return is_year(raw).then_some(Weight::Word);
    }
    let lower = raw.to_lowercase();
    if letters + digits < 2 || STOPWORDS.contains(&lower.as_str()) {
        return None;
    }
    let chars: Vec<char> = raw.chars().collect();
    let inner_upper = chars.windows(2).any(|w| w[0].is_lowercase() && w[1].is_uppercase());
    let joined = chars
        .windows(3)
        .any(|w| w[0].is_alphanumeric() && matches!(w[1], '_' | '.') && w[2].is_alphanumeric());
    if digits > 0 || inner_upper || joined || raw.contains('_') {
        return Some(Weight::Identifier);
    }
    if letters >= 2 && chars.iter().filter(|c| c.is_alphabetic()).all(|c| c.is_uppercase()) {
        return Some(Weight::Caps);
    }
    Some(Weight::Word)
}

fn clean(token: &str) -> &str {
    token.trim_matches(|c: char| !c.is_alphanumeric() && c != '_')
}

pub fn terms(query: &str) -> Vec<Term> {
    let mut out: Vec<Term> = Vec::new();
    let pieces = query.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '(' | ')' | ',' | ';' | '|' | '+' | '?' | '!' | '*' | '<' | '>' | '[' | ']'
                    | '{' | '}' | '\'' | '=' | '/' | '&'
            )
    });
    for raw in pieces {
        if raw.starts_with('-') && raw.len() > 1 && !raw[1..].starts_with('-') {
            continue;
        }
        if raw.split_once(':').is_some_and(|(p, _)| {
            matches!(p.to_lowercase().as_str(), "site" | "inurl" | "intitle" | "filetype" | "intext")
        }) {
            continue;
        }
        let token = clean(raw.trim_end_matches(':'));
        if token.is_empty() || OPERATORS.contains(&token) {
            continue;
        }
        let Some(weight) = weigh(token) else { continue };
        let text = token.to_lowercase();
        if let Some(t) = out.iter_mut().find(|t| t.text == text) {
            t.weight = t.weight.max(weight);
        } else {
            out.push(Term { text, weight });
        }
    }
    let ops: Vec<&str> = query.split_whitespace().collect();
    if ops.contains(&"OR") {
        for t in out.iter_mut() {
            if t.weight == Weight::Identifier && t.text.chars().all(|c| c.is_alphabetic()) {
                t.weight = Weight::Caps;
            }
        }
    }
    out
}

pub struct Text {
    words: Vec<String>,
    squashed: String,
}

impl Text {
    pub fn of(hit: &Hit) -> Text {
        let joined = format!("{} {} {}", hit.title, url_words(&hit.url), hit.snippet);
        let lower = joined.to_lowercase();
        let words = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| stem(w).to_string())
            .collect();
        Text { words, squashed: squash_word(&lower) }
    }

    pub fn has(&self, term: &Term) -> bool {
        let squashed = term.squashed();
        if squashed.is_empty() {
            return false;
        }
        let simple = term.text.chars().all(char::is_alphanumeric);
        if simple {
            let want = stem(&term.text);
            let short = want.chars().count() <= 3;
            if self.words.iter().any(|w| if short { w == want } else { w.starts_with(want) }) {
                return true;
            }
            if term.weight == Weight::Word && squashed.chars().count() < 7 {
                return false;
            }
        }
        squashed.chars().count() > 3 && self.squashed.contains(&squashed)
    }
}

fn url_words(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else { return url.to_string() };
    format!("{} {}", u.host_str().unwrap_or_default(), u.path())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Score {
    pub matched: u32,
    pub total: u32,
    pub identifier: bool,
    pub terms: u32,
}

impl Score {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 { 1.0 } else { self.matched as f32 / self.total as f32 }
    }
}

pub struct Gate {
    terms: Vec<Term>,
    need: u32,
    need_terms: u32,
    has_identifiers: bool,
}

impl Gate {
    pub fn new(query: &str) -> Gate {
        let terms = terms(query);
        let total: u32 = terms.iter().map(|t| t.weight as u32).sum();
        let need = ((total as f32 * 0.35).ceil() as u32).clamp(2, 4).min(total);
        let need_terms = match terms.len() {
            0 | 1 => terms.len() as u32,
            2..=5 => 2,
            _ => 3,
        };
        let has_identifiers = terms.iter().any(|t| t.weight == Weight::Identifier);
        Gate { terms, need, need_terms, has_identifiers }
    }

    pub fn terms(&self) -> &[Term] {
        &self.terms
    }

    pub fn score(&self, hit: &Hit) -> Score {
        let text = Text::of(hit);
        let mut matched = 0;
        let mut identifier = false;
        let mut count = 0;
        for t in &self.terms {
            if text.has(t) {
                matched += t.weight as u32;
                count += 1;
                identifier |= t.weight == Weight::Identifier;
            }
        }
        Score {
            matched,
            total: self.terms.iter().map(|t| t.weight as u32).sum(),
            identifier,
            terms: count,
        }
    }

    pub fn passes(&self, score: &Score) -> bool {
        if self.terms.is_empty() {
            return true;
        }
        score.matched >= self.need
            && score.terms >= self.need_terms
            && (!self.has_identifiers || score.identifier)
    }

    pub fn relevant(&self, hit: &Hit) -> bool {
        self.passes(&self.score(hit))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub query: String,
    pub label: &'static str,
}

pub fn variants(query: &str) -> Vec<Variant> {
    let mut out = vec![Variant { query: query.to_string(), label: "the query as written" }];
    let terms = terms(query);
    let mut ranked: Vec<(usize, &Term)> = terms.iter().enumerate().collect();
    ranked.sort_by(|a, b| b.1.weight.cmp(&a.1.weight).then(a.0.cmp(&b.0)));
    let identifiers = terms.iter().filter(|t| t.weight == Weight::Identifier).count();
    let keep = (identifiers + 1).clamp(3, 5);
    let mut chosen: Vec<(usize, &Term)> = ranked.into_iter().take(keep).collect();
    chosen.sort_by_key(|(i, _)| *i);
    let short: Vec<&str> = chosen.iter().map(|(_, t)| t.text.as_str()).collect();
    let short_query = short.join(" ");
    if !short_query.is_empty() && short.len() < terms.len() {
        out.push(Variant { query: short_query, label: "a shorter query" });
    }
    if identifiers > 0 {
        let quoted: Vec<String> = chosen
            .iter()
            .map(|(_, t)| {
                if t.weight == Weight::Identifier { format!("\"{}\"", t.text) } else { t.text.clone() }
            })
            .collect();
        let quoted = quoted.join(" ");
        if out.iter().all(|v| v.query != quoted) {
            out.push(Variant { query: quoted, label: "the rare words in quotes" });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(q: &str) -> Vec<(String, Weight)> {
        terms(q).into_iter().map(|t| (t.text, t.weight)).collect()
    }

    fn hit(title: &str, url: &str, snippet: &str) -> Hit {
        Hit { title: title.into(), url: url.into(), snippet: snippet.into(), source: "test".into() }
    }

    #[test]
    fn rare_tokens_weigh_most_and_stopwords_drop() {
        use Weight::*;
        assert_eq!(
            words("vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids"),
            vec![
                ("vllm".into(), Identifier),
                ("deepseek_v41".into(), Identifier),
                ("compressor".into(), Word),
                ("ratio".into(), Word),
                ("kv_source_layer_ids".into(), Identifier),
            ]
        );
        assert_eq!(
            words("how to use the XTOOL A30M VCI with Qwen3.8 in 2026"),
            vec![
                ("xtool".into(), Caps),
                ("a30m".into(), Identifier),
                ("vci".into(), Caps),
                ("qwen3.8".into(), Identifier),
                ("2026".into(), Word),
            ]
        );
        assert_eq!(
            words("\"Apex Payments\" merchant OR \"payment processing\" -scam site:example.com"),
            vec![
                ("apex".into(), Word),
                ("payments".into(), Word),
                ("merchant".into(), Word),
                ("payment".into(), Word),
                ("processing".into(), Word),
            ]
        );
        assert_eq!(words("kind 38421")[1], ("38421".into(), Identifier));
    }

    #[test]
    fn identifiers_match_across_spelling() {
        let gate = Gate::new("deepseek_v41 TurboQuant mesh-llm");
        let text = Text::of(&hit(
            "DeepSeek-V4.1 with Turbo Quant",
            "https://github.com/x/mesh-llm",
            "",
        ));
        let has: Vec<bool> = gate.terms().iter().map(|t| text.has(t)).collect();
        assert_eq!(has, [true, true, true]);
        let text = Text::of(&hit("Turbo charger", "https://a.example/", ""));
        assert!(!text.has(&gate.terms()[1]));
        let rust = Gate::new("rust compiler");
        let trusted = Text::of(&hit("Trusted compilers", "https://a.example/", ""));
        assert!(!trusted.has(&rust.terms()[0]), "rust is not found inside trusted");
        assert!(trusted.has(&rust.terms()[1]));
    }

    #[test]
    fn a_hit_must_name_the_rare_token() {
        let gate = Gate::new("XTOOL A30M");
        assert!(!gate.relevant(&hit("xTool laser cutters", "https://www.xtool.com/", "Laser engraving.")));
        assert!(gate.relevant(&hit("XTOOL A30M Full System OBD2 Scanner", "https://x.example/", "")));
        let gate = Gate::new("Ireland marked gas oil green diesel use in generator Revenue rules");
        assert!(!gate.relevant(&hit("Ireland - Wikipedia", "https://en.wikipedia.org/wiki/Ireland", "Ireland is an island.")));
        assert!(gate.relevant(&hit(
            "Marked mineral oil (green diesel) - Revenue",
            "https://www.revenue.ie/en/marked-oil",
            "Rules for using marked gas oil in a generator.",
        )));
        let gate = Gate::new("gov.ie household emergency preparedness 72 hours guidance Ireland supplies list");
        assert!(!gate.relevant(&hit("Government of Ireland: Welcome to gov.ie", "https://www.gov.ie/", "")));
        assert!(gate.relevant(&hit(
            "Be Emergency Ready - Gov.ie",
            "https://www.gov.ie/en/office-of-emergency-planning/",
            "Prepare your household for an emergency.",
        )));
    }

    #[test]
    fn a_long_query_gets_shorter_and_quoted_variants() {
        let v = variants("vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids");
        let q: Vec<&str> = v.iter().map(|v| v.query.as_str()).collect();
        assert_eq!(
            q,
            [
                "vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids",
                "vllm deepseek_v41 compressor kv_source_layer_ids",
                "\"vllm\" \"deepseek_v41\" compressor \"kv_source_layer_ids\"",
            ]
        );
        assert_eq!(variants("rust serde").len(), 1);
        let v = variants("Ireland is it legal for homeowner to do own electrical work Safe Electric RECI certificate required");
        assert_eq!(v.len(), 2);
        assert_eq!(v[1].query, "ireland legal reci", "{v:?}");
    }
}
