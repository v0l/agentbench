use axum::Router;
use std::collections::{BTreeMap, BTreeSet};

const METHODS: [&str; 9] = ["get", "head", "delete", "options", "patch", "post", "put", "trace", "connect"];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RouteRow {
    pub path: String,
    pub method: String,
}

pub fn table<S>(router: &Router<S>) -> Vec<RouteRow> {
    let text = format!("{router:#?}");
    let end = text.find("fallback_router:").unwrap_or(text.len());
    let lines: Vec<&str> = text[..end].lines().collect();
    let mut methods: BTreeMap<u32, BTreeSet<&str>> = BTreeMap::new();
    let mut paths: BTreeMap<u32, String> = BTreeMap::new();
    let mut current = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if line == "RouteId(" && i + 2 < lines.len() {
            let id: Option<u32> = lines[i + 1].trim().trim_end_matches(',').parse().ok();
            match (id, lines[i + 2].trim().strip_prefix("): \"")) {
                (Some(id), Some(path)) => {
                    paths.insert(id, path.trim_end_matches("\",").to_string());
                    current = None;
                }
                (id, None) => current = id,
                _ => {}
            }
            i += 3;
            continue;
        }
        if let Some(id) = current
            && let Some(method) = METHODS.iter().find(|m| line == format!("{m}: Route,") || line == format!("{m}: BoxedHandler,"))
        {
            methods.entry(id).or_default().insert(method);
        }
        i += 1;
    }
    let mut rows: Vec<RouteRow> = methods
        .iter()
        .filter_map(|(id, set)| paths.get(id).map(|path| (path, set)))
        .flat_map(|(path, set)| set.iter().map(|m| RouteRow { path: path.clone(), method: m.to_uppercase() }))
        .collect();
    rows.sort();
    rows
}

pub struct Ids {
    pub project: agentbench_core::Id,
    pub issue: agentbench_core::Id,
    pub session: agentbench_core::SessionId,
    pub worktree: agentbench_core::Id,
}

pub fn fill(path: &str, ids: &Ids) -> String {
    let mut out = Vec::new();
    let mut before = "";
    for segment in path.split('/') {
        let value = match segment {
            "{id}" => match before {
                "projects" => ids.project.to_string(),
                "issues" => ids.issue.to_string(),
                "sessions" => ids.session.to_string(),
                "worktrees" => ids.worktree.to_string(),
                "approvals" => "none".to_string(),
                _ => "1".to_string(),
            },
            "{number}" => "9".into(),
            "{mid}" => "1".into(),
            "{name}" => "echo".into(),
            "{handle}" => "h".into(),
            "{file}" => "1".into(),
            other => other.to_string(),
        };
        out.push(value);
        before = segment;
    }
    out.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};

    #[test]
    fn the_table_lists_every_method_of_every_path() {
        let router: Router = Router::new()
            .route("/a", get(|| async {}).post(|| async {}))
            .route("/b/{id}", post(|| async {}))
            .route("/c", get(|| async {}));
        let rows: Vec<(String, String)> = table(&router).into_iter().map(|r| (r.method, r.path)).collect();
        assert_eq!(
            rows,
            vec![
                ("GET".to_string(), "/a".to_string()),
                ("POST".to_string(), "/a".to_string()),
                ("POST".to_string(), "/b/{id}".to_string()),
                ("GET".to_string(), "/c".to_string()),
            ]
        );
    }
}
