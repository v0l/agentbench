use serde_json::{Value, json};

pub struct Recorded {
    pub messages: Vec<Value>,
    pub needles: Vec<(&'static str, &'static str)>,
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    fn pick<'a>(&mut self, list: &[&'a str]) -> &'a str {
        list[self.next() as usize % list.len()]
    }
}

const CRATES: [&str; 8] = ["alpha-core", "alpha-net", "beta-store", "beta-ui", "gamma-cli", "delta-sync", "alpha-docs", "beta-jobs"];
const VERBS: [&str; 6] = ["Compiling", "Checking", "Building", "Linking", "Finished", "Running"];
const WORDS: [&str; 12] = ["queue", "worker", "retry", "cache", "index", "ledger", "socket", "buffer", "stream", "schema", "report", "budget"];

pub fn tokens_estimate(messages: &[Value]) -> u64 {
    let mut n = 0u64;
    for m in messages {
        let text = serde_json::to_string(m).unwrap_or_default();
        let mut run = 0u64;
        let mut punct = false;
        for c in text.chars() {
            if c.is_alphanumeric() {
                run += 1;
                punct = false;
            } else {
                n += run.div_ceil(4);
                run = 0;
                if !punct {
                    n += 1;
                }
                punct = true;
            }
        }
        n += run.div_ceil(4);
    }
    n
}

fn build_log(rng: &mut Lcg, lines: usize) -> String {
    let mut out = String::new();
    for i in 0..lines {
        out.push_str(&format!("   {} {} v0.{}.{} (/work/alpha/crates/{}) unit_{}_{}\n", rng.pick(&VERBS[..3]), rng.pick(&CRATES), i % 9, i % 31, rng.pick(&CRATES), i, rng.next() % 100_000));
    }
    out.push_str("error[E0599]: no method named `frobnicate_ledger` found for struct `Widget` in the current scope\n");
    out.push_str("  --> /work/alpha/crates/alpha-core/src/widget.rs:42:14\n");
    out.push_str("warning: unused import: `std::collections::HashMap`\n");
    out.push_str("test result: FAILED. 41 passed; 2 failed; 0 ignored; finished in 12.80s\n");
    out
}

fn issue_list(rng: &mut Lcg, rows: usize) -> String {
    let rows: Vec<Value> = (0..rows)
        .map(|i| {
            json!({
                "id": 1000 + i,
                "ticket": format!("ticket_{}_{}", i, rng.next() % 100_000),
                "title": format!("{} {} {} for project {} t{}", rng.pick(&WORDS), rng.pick(&WORDS), rng.pick(&["crash", "slowdown", "leak", "rename"]), rng.pick(&["alpha", "beta"]), rng.next() % 100_000),
                "state": rng.pick(&["backlog", "todo", "doing", "review", "done"]),
                "priority": i % 7,
                "labels": ["ui", "cost"],
                "body_start": format!("The {} of the {} fails when the {} is full and the user retries twice, see case_{}_{}", rng.pick(&WORDS), rng.pick(&WORDS), rng.pick(&WORDS), i, rng.next() % 100_000),
            })
        })
        .collect();
    serde_json::to_string_pretty(&rows).unwrap()
}

fn json_blob(rng: &mut Lcg) -> String {
    let items: Vec<Value> = (0..160).map(|i| json!({"key": format!("item_{i}"), "value": rng.next() % 10_000, "note": rng.pick(&WORDS)})).collect();
    serde_json::to_string_pretty(&json!({"service": "beta-store", "host": "192.0.2.17", "gateway": "192.0.2.1", "items": items, "owner": "example-team", "probe": "gateway_probe_ok", "token_ttl_seconds": 3600})).unwrap()
}

fn web_page(rng: &mut Lcg) -> String {
    let mut out = String::from("# Notes on the retry budget\n\n");
    for i in 0..60 {
        out.push_str(&format!("{}. The {} keeps a {} for each {} and drops it after {} seconds. See http://198.51.100.{}/docs/{} note_{}_{}.\n", i + 1, rng.pick(&WORDS), rng.pick(&WORDS), rng.pick(&WORDS), 5 + i % 40, 1 + i % 200, rng.pick(&WORDS), i, rng.next() % 100_000));
    }
    out.push_str("The documented default for the retry budget is nineteen attempts per hour.\n");
    out
}

fn source_file(rng: &mut Lcg) -> String {
    let mut out = String::from("use std::collections::BTreeMap;\n\npub struct Ledger {\n    rows: BTreeMap<u64, String>,\n}\n\nimpl Ledger {\n");
    for i in 0..90 {
        out.push_str(&format!("    pub fn {}_{}(&self, id: u64) -> Option<&String> {{\n        self.rows.get(&(id + {}))\n    }}\n\n", rng.pick(&WORDS), i, i));
    }
    out.push_str("    pub fn settle_quarterly_rebate(&self) -> u64 {\n        7311\n    }\n}\n");
    out
}

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"role": "assistant", "content": "", "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]})
}

fn result(id: &str, text: &str) -> Value {
    json!({"role": "tool", "tool_call_id": id, "content": text})
}

pub fn recorded() -> Recorded {
    let mut rng = Lcg(2727);
    let mut m = vec![json!({"role": "system", "content": format!("You are a coding agent in the alpha project at /work/alpha. {}", "Prefer the tracker tools to the REST API. ".repeat(20))})];
    m.push(json!({"role": "user", "content": "Fix the failing ledger tests in alpha-core and check the retry budget in the docs."}));
    let mut n = 0;
    let mut turn = |m: &mut Vec<Value>, name: &str, args: Value, text: String, said: &str| {
        n += 1;
        let id = format!("c{n}");
        m.push(call(&id, name, args));
        m.push(result(&id, &text));
        m.push(json!({"role": "assistant", "content": said}));
    };
    turn(&mut m, "list_issues", json!({"state": "todo"}), issue_list(&mut rng, 60), "I decided to start with the failing build.");
    turn(&mut m, "bash", json!({"command": "cargo test -p alpha-core"}), build_log(&mut rng, 420), "The build fails in widget.rs.");
    turn(&mut m, "read_file", json!({"path": "/work/alpha/crates/alpha-core/src/ledger.rs"}), source_file(&mut rng), "The ledger is a plain map.");
    turn(&mut m, "web_fetch", json!({"url": "http://198.51.100.7/docs/retry"}), web_page(&mut rng), "The plan is to keep the default budget.");
    turn(&mut m, "get_issue", json!({"id": 1004}), json_blob(&mut rng), "The service answers from 192.0.2.17.");
    for i in 0..11 {
        let short = format!("ok {} {}\n", rng.pick(&WORDS), i);
        turn(&mut m, "bash", json!({"command": format!("echo step {i}")}), short, "Going on.");
        turn(&mut m, "edit_file", json!({"path": "/work/alpha/crates/alpha-core/src/widget.rs"}), format!("edited widget.rs hunk {i}"), "Edited.");
    }
    turn(&mut m, "bash", json!({"command": "cargo test -p alpha-core"}), build_log(&mut rng, 140), "Still failing, going with a smaller fix.");
    m.push(json!({"role": "user", "content": "Also note the parser in beta-ui."}));
    turn(&mut m, "bash", json!({"command": "cargo clippy -p beta-ui"}), build_log(&mut rng, 80), "Done.");
    Recorded {
        messages: m,
        needles: vec![
            ("frobnicate_ledger", "no method named `frobnicate_ledger`"),
            ("settle_quarterly_rebate", "settle_quarterly_rebate"),
            ("nineteen attempts per hour", "nineteen attempts per hour"),
            ("gateway_probe_ok", "gateway_probe_ok"),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_generator_is_deterministic_and_has_the_shape_of_a_real_session() {
        let a = recorded();
        let b = recorded();
        assert_eq!(a.messages, b.messages);
        assert!((85..=100).contains(&a.messages.len()), "{}", a.messages.len());
        let sizes: Vec<usize> = a.messages.iter().filter(|m| m["role"] == "tool").map(|m| m["content"].as_str().unwrap().len()).collect();
        assert!(sizes.iter().any(|s| *s > 25_000), "a build log over 25 KB");
        assert!(sizes.iter().any(|s| (8_000..40_000).contains(s)), "an issue list, a page, a blob");
        assert!(sizes.iter().filter(|s| **s < 100).count() >= 20, "short results");
    }

    #[test]
    fn the_generated_text_names_no_real_project_path_or_address() {
        let text = serde_json::to_string(&recorded().messages).unwrap();
        let deny = ["/home/", "/Users/", "172.16.", "192.168."];
        for d in deny {
            assert!(!text.contains(d), "{d}");
        }
    }
}
