use crate::probe::{ANDROID, CORE_DISK, CUDA_TOOLS, DATA_DISK, DISPLAY_TOOLS, FONTS, GPU, GPU_RUN, MAC_SSH, WIN_SSH};
use crate::store::Store;
use agentbench_core::{Id, Issue};

pub struct Rule {
    pub keywords: &'static [&'static str],
    pub needs: &'static [&'static str],
}

pub const RULES: &[Rule] = &[
    Rule { keywords: &["gpu-run", "nvidia-smi", "cuda", "gpu0", "gpu1", "waiting-gpu", "needs-gpu"], needs: &[GPU, GPU_RUN] },
    Rule { keywords: &["ncu", "nsys", "nvcc"], needs: &[GPU, GPU_RUN, CUDA_TOOLS] },
    Rule { keywords: &["android emulator", "emulator", "adb", "-gpu guest", "apk"], needs: &[ANDROID] },
    Rule { keywords: &["ssh mac", "mac test", "the macbook", "aarch64-apple", "metal"], needs: &[MAC_SSH] },
    Rule { keywords: &["ssh win", "windows box", "windows test box"], needs: &[WIN_SSH] },
    Rule { keywords: &["/core", "hf_hub_cache", "hf download", "model weights"], needs: &[CORE_DISK] },
    Rule { keywords: &["/mnt/data", "cargo-target"], needs: &[DATA_DISK] },
    Rule { keywords: &["screenshot", "screenshots", "kittest", "headless sway", "lavapipe", "egui test", "egui tests"], needs: &[FONTS, DISPLAY_TOOLS] },
];

pub const PINNED_PROJECTS: &[(&str, &[&str])] = &[
    ("inference-bench", &[GPU]),
    ("tvbench", &[GPU]),
    ("hwmedia", &[GPU]),
    ("diagbench", &[GPU]),
];

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn mentions(text: &str, keyword: &str) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find(keyword) {
        let start = from + at;
        let end = start + keyword.len();
        let before_ok = match text[..start].chars().next_back() {
            None => true,
            Some(p) if keyword.starts_with(is_word) => !is_word(p),
            Some(p) => p.is_whitespace() || "\"'=(`".contains(p),
        };
        let after_ok = !keyword.ends_with(is_word) || !text[end..].chars().next().is_some_and(is_word);
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

pub fn docs_only(title: &str, labels: &[String]) -> bool {
    let t = title.trim().to_ascii_lowercase();
    t.starts_with("docs") || t.starts_with("doc:") || labels.iter().any(|l| l.eq_ignore_ascii_case("docs") || l.eq_ignore_ascii_case("documentation"))
}

pub fn derive(title: &str, body: &str, labels: &[String], project: &str, project_needs: Option<&[String]>) -> Vec<String> {
    let text = format!("{title}\n{body}\n{}", labels.join("\n")).to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut add = |n: &str| {
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    };
    for rule in RULES {
        if rule.keywords.iter().any(|k| mentions(&text, k)) {
            rule.needs.iter().for_each(|n| add(n));
        }
    }
    if project.eq_ignore_ascii_case("inference-bench") && mentions(&text, "perf") {
        add(GPU);
        add(GPU_RUN);
    }
    match project_needs {
        Some(list) => list.iter().for_each(|n| add(n)),
        None => {
            if !docs_only(title, labels)
                && let Some((_, pinned)) = PINNED_PROJECTS.iter().find(|(name, _)| name.eq_ignore_ascii_case(project))
            {
                pinned.iter().for_each(|n| add(n));
            }
        }
    }
    out
}

pub fn project_needs_key(project: Id) -> String {
    format!("project_needs_{project}")
}

pub fn project_needs(store: &Store, project: Id) -> Option<Vec<String>> {
    let raw = store.setting(&project_needs_key(project)).ok().flatten()?;
    Some(parse_list(&raw))
}

pub fn parse_list(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in raw.split(|c: char| c == ',' || c.is_whitespace()).map(|n| n.trim().to_ascii_lowercase()).filter(|n| !n.is_empty()) {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

pub fn set_project_needs(store: &Store, project: Id, raw: &str) -> Result<Vec<String>, String> {
    let list = parse_list(raw);
    if let Some(bad) = list.iter().find(|n| !crate::probe::ALL.contains(&n.as_str())) {
        return Err(format!("{bad} is not a capability; the known ones are {}", crate::probe::ALL.join(", ")));
    }
    store.set_setting(&project_needs_key(project), &list.join(",")).map_err(|e| e.0)?;
    Ok(list)
}

pub fn of_issue(store: &Store, issue: &Issue) -> Vec<String> {
    let project = store.project(issue.project_id).map(|p| p.name).unwrap_or_default();
    let set = project_needs(store, issue.project_id);
    derive(&issue.title, &issue.body, &issue.labels, &project, set.as_deref())
}

pub fn node_refusal(node: &agentbench_core::nodes::Node, wanted: &[String]) -> Option<String> {
    let lacking: Vec<&str> = wanted.iter().map(String::as_str).filter(|w| !node.caps.iter().any(|c| c == w)).collect();
    (!lacking.is_empty()).then(|| format!("node {} lacks {}; pass force: true to place it there anyway", node.name, lacking.join(", ")))
}

pub fn unplaceable_key(issue: Id, node: Id) -> String {
    format!("unplaceable_{issue}_{node}")
}

pub fn unplaceable(store: &Store, issue: Id, node: Id) -> Option<String> {
    store.setting(&unplaceable_key(issue, node)).ok().flatten().filter(|v| !v.is_empty())
}

const MISSING_PHRASES: &[&str] = &["no gpu", "not installed", "no such file", "not on this node", "no android sdk", "command not found", "has no gpu", "no fonts", "cannot find a font"];

pub fn missing_from_reply(reply: &str, issue_text: &str) -> Vec<String> {
    let lower = reply.to_ascii_lowercase();
    if !MISSING_PHRASES.iter().any(|p| lower.contains(p)) {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for (words, cap) in [
        (&["gpu", "cuda", "nvidia", "nvcc", "ncu", "gpu-run"][..], GPU),
        (&["android", "emulator", "adb"][..], ANDROID),
        (&["font", "fonts"][..], FONTS),
        (&["/mnt/data"][..], DATA_DISK),
        (&["/core"][..], CORE_DISK),
        (&["ssh mac", "macbook"][..], MAC_SSH),
        (&["ssh win"][..], WIN_SSH),
        (&["sway", "grim"][..], DISPLAY_TOOLS),
    ] {
        let said = words.iter().any(|w| mentions(&lower, w));
        let named = words.iter().any(|w| mentions(&issue_text.to_ascii_lowercase(), w)) || cap == FONTS;
        if said && named && !out.iter().any(|o| o == cap) {
            out.push(cap.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(title: &str, body: &str) -> Vec<String> {
        derive(title, body, &[], "agentbench", None)
    }

    #[test]
    fn gpu_keywords_need_gpu_and_the_lock_helper() {
        assert_eq!(d("profile the kernel", "run it with gpu-run any"), [GPU, GPU_RUN]);
        assert_eq!(d("x", "needs CUDA"), [GPU, GPU_RUN]);
        let with_label = derive("x", "", &["waiting-gpu".to_string()], "agentbench", None);
        assert_eq!(with_label, [GPU, GPU_RUN]);
    }

    #[test]
    fn profilers_also_need_the_cuda_tools() {
        assert_eq!(d("ncu report", ""), [GPU, GPU_RUN, CUDA_TOOLS]);
    }

    #[test]
    fn android_keywords() {
        assert_eq!(d("run the Android emulator step", ""), [ANDROID]);
        assert_eq!(d("adb logcat", ""), [ANDROID]);
        assert_eq!(d("build the APK", ""), [ANDROID]);
        assert_eq!(d("run with -gpu guest", ""), [ANDROID]);
    }

    #[test]
    fn mac_and_windows_keywords() {
        assert_eq!(d("test on ssh mac", ""), [MAC_SSH]);
        assert_eq!(d("aarch64-apple-darwin build", ""), [MAC_SSH]);
        assert_eq!(d("Metal shader", ""), [MAC_SSH]);
        assert_eq!(d("check the Windows box", ""), [WIN_SSH]);
    }

    #[test]
    fn disks_and_display() {
        assert_eq!(d("download with hf download", ""), [CORE_DISK]);
        assert_eq!(d("put it under /core/models", ""), [CORE_DISK]);
        assert_eq!(d("CARGO_TARGET_DIR=/mnt/data/cargo-target/x", ""), [DATA_DISK]);
        assert_eq!(d("add a kittest", ""), [FONTS, DISPLAY_TOOLS]);
        assert_eq!(d("take screenshots headless", ""), [FONTS, DISPLAY_TOOLS]);
    }

    #[test]
    fn a_core_crate_path_or_a_plain_word_is_not_a_need() {
        assert!(d("edit crates/core/src/lib.rs", "the corelib and a metallic finish and apkg").is_empty());
    }

    #[test]
    fn perf_on_inference_bench_needs_the_gpu() {
        assert_eq!(derive("perf regression", "", &[], "inference-bench", Some(&[])), [GPU, GPU_RUN]);
        assert!(derive("perf regression", "", &[], "agentbench", None).is_empty());
    }

    #[test]
    fn a_pinned_project_needs_its_caps_unless_the_issue_is_docs_only() {
        assert_eq!(derive("fix the loader", "", &[], "tvbench", None), [GPU]);
        assert!(derive("docs: describe the loader", "", &[], "tvbench", None).is_empty());
        assert!(derive("fix the loader", "", &["docs".to_string()], "diagbench", None).is_empty());
    }

    #[test]
    fn a_project_setting_replaces_the_default_pin_and_adds_to_the_keywords() {
        let set = ["fonts".to_string()];
        assert_eq!(derive("fix the loader", "", &[], "tvbench", Some(&set)), [FONTS]);
        assert_eq!(derive("fix the loader", "", &[], "tvbench", Some(&[])), Vec::<String>::new());
        assert_eq!(derive("gpu-run it", "", &[], "x", Some(&set)), [GPU, GPU_RUN, FONTS]);
    }

    #[test]
    fn the_project_setting_is_stored_and_validated() {
        let store = Store::memory().unwrap();
        assert_eq!(project_needs(&store, 5), None);
        assert_eq!(set_project_needs(&store, 5, "GPU, fonts gpu").unwrap(), ["gpu", "fonts"]);
        assert_eq!(project_needs(&store, 5), Some(vec!["gpu".to_string(), "fonts".to_string()]));
        assert!(set_project_needs(&store, 5, "gpu,wings").is_err());
        assert_eq!(set_project_needs(&store, 6, "").unwrap(), Vec::<String>::new());
        assert_eq!(project_needs(&store, 6), Some(Vec::new()));
    }

    #[test]
    fn a_reply_naming_a_missing_tool_the_issue_uses_yields_the_cap() {
        let issue = "profile with ncu on the GPU and run the Android emulator";
        assert_eq!(missing_from_reply("BLOCKED #1 this node has no GPU", issue), [GPU]);
        assert_eq!(missing_from_reply("adb: command not found", issue), [ANDROID]);
        assert!(missing_from_reply("BLOCKED #1 needs the API token", issue).is_empty());
        assert!(missing_from_reply("no GPU here", "rename a field").is_empty());
    }
}
