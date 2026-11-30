use super::relevance::Gate;
use super::{Hit, parse_bing, parse_duckduckgo};

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/web/{name}.html", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn kept(query: &str, hits: &[Hit]) -> Vec<String> {
    let gate = Gate::new(query);
    hits.iter().filter(|h| gate.relevant(h)).map(|h| h.title.clone()).collect()
}

const JUNK: &[(&str, &str)] = &[
    ("bing_turboquant", "TurboQuant arxiv KV cache vector quantization polar rotation near-optimal distortion"),
    ("bing_luminal", "luminal Rust ML compiler search-based kernel fusion CUDA Metal"),
    ("bing_deepseek_v41", "vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids"),
    ("bing_xtool_a30m", "XTOOL A30M VCI protocol ELM327 compatible Bluetooth chip teardown"),
    ("bing_ripe_geofeed", "RIPE database inetnum geofeed attribute \"unknown attribute\" remarks geofeed"),
    ("bing_mirage", "Mirage persistent kernel mega-kernel LLM inference compiler superoptimizer"),
    ("bing_allstric", "Allstric OBD2 scanner Bluetooth ELM327"),
    (
        "bing_ireland_diesel",
        "Ireland marked gas oil green diesel use in generator Revenue rules kerosene heating oil in diesel generator",
    ),
];

#[test]
fn the_audit_junk_pages_are_rejected_whole() {
    for (page, query) in JUNK {
        let hits = parse_bing(&fixture(page)).unwrap();
        assert!(hits.len() >= 4, "{page} parsed {} results", hits.len());
        let left = kept(query, &hits);
        assert!(left.is_empty(), "{page} kept junk for {query:?}: {left:?}");
    }
}

const GOOD: &[(&str, &str, usize)] = &[
    ("bing_xtool_short", "XTOOL A30M", 5),
    ("bing_epa_wells", "EPA Ireland private wells E. coli contaminated percentage Focus on Private Water Supplies", 5),
    ("ddg_deepseek_v41", "vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids", 3),
    ("ddg_mirage", "Mirage persistent kernel mega-kernel LLM inference compiler superoptimizer", 6),
    ("ddg_allstric", "Allstric OBD2 scanner Bluetooth ELM327", 6),
    ("ddg_luminal", "luminal Rust ML compiler search-based kernel fusion CUDA Metal", 5),
    ("ddg_xtool_a30m", "XTOOL A30M VCI protocol ELM327 compatible Bluetooth chip teardown", 4),
];

#[test]
fn the_good_pages_keep_their_relevant_results() {
    for (page, query, at_least) in GOOD {
        let page_text = fixture(page);
        let hits = if page.starts_with("bing") {
            parse_bing(&page_text).unwrap()
        } else {
            parse_duckduckgo(&page_text).unwrap()
        };
        let left = kept(query, &hits);
        let dropped: Vec<&String> =
            hits.iter().map(|h| &h.title).filter(|t| !left.contains(t)).collect();
        println!("{page}: kept {}, dropped {dropped:?}", left.len());
        assert!(
            left.len() >= *at_least,
            "{page} kept {} of {} for {query:?}: {left:?}",
            left.len(),
            hits.len()
        );
    }
}

#[test]
fn the_kept_results_name_the_rare_token() {
    let hits = parse_duckduckgo(&fixture("ddg_deepseek_v41")).unwrap();
    let gate = Gate::new("vLLM deepseek_v41 compressor ratio 1 kv_source_layer_ids");
    for h in hits.iter().filter(|h| gate.relevant(h)) {
        let all = format!("{} {} {}", h.title, h.url, h.snippet).to_lowercase().replace(['-', '.', '_'], "");
        assert!(
            all.contains("deepseekv41") || all.contains("kvsourcelayerids"),
            "kept without the identifier: {h:?}"
        );
    }
}
