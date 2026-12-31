use crate::probe::{ANDROID, CORE_DISK, CUDA_TOOLS, DATA_DISK, DISPLAY_TOOLS, DOCKER, FONTS, GH_AUTH, GPU, GPU_NVIDIA, GPU_RUN, HELM, KUBECTL, MAC_SSH, VIRSH, WIN_SSH};
use crate::store::Store;
use agentbench_core::{Id, Issue};

pub struct Rule {
    pub commands: &'static [&'static str],
    pub words: &'static [&'static str],
    pub needs: &'static [&'static str],
}

pub const RULES: &[Rule] = &[
    Rule { commands: &["gpu-run", "nvidia-smi", "waiting-gpu"], words: &["cuda", "gpu0", "gpu1"], needs: &[GPU_NVIDIA, GPU_RUN] },
    Rule { commands: &["ncu", "nsys", "nvcc"], words: &[], needs: &[GPU_NVIDIA, GPU_RUN, CUDA_TOOLS] },
    Rule { commands: &["adb", "-gpu guest", "android emulator"], words: &["emulator", "apk"], needs: &[ANDROID] },
    Rule { commands: &["ssh mac", "aarch64-apple"], words: &["mac test", "the macbook", "metal"], needs: &[MAC_SSH] },
    Rule { commands: &["ssh win"], words: &["windows box", "windows test box"], needs: &[WIN_SSH] },
    Rule { commands: &["hf download"], words: &["/core/", "hf_hub_cache", "model weights"], needs: &[CORE_DISK] },
    Rule { commands: &[], words: &["/mnt/data", "cargo-target"], needs: &[DATA_DISK] },
    Rule { commands: &["headless sway"], words: &["screenshot", "screenshots", "kittest", "lavapipe", "egui test", "egui tests"], needs: &[FONTS, DISPLAY_TOOLS] },
    Rule { commands: &["gh pr", "gh issue", "gh api", "gh run", "gh release", "gh repo", "gh workflow", "gh auth"], words: &["gh"], needs: &[GH_AUTH] },
    Rule { commands: &["docker run", "docker build", "docker compose", "docker exec", "docker ps"], words: &["docker"], needs: &[DOCKER] },
    Rule { commands: &["kubectl"], words: &[], needs: &[KUBECTL] },
    Rule { commands: &["helm install", "helm upgrade", "helm list"], words: &["helm"], needs: &[HELM, KUBECTL] },
    Rule { commands: &["virsh"], words: &[], needs: &[VIRSH] },
];

pub fn ssh_needs(text: &str, ssh_caps: &[String]) -> Vec<String> {
    let text = text.to_ascii_lowercase();
    let copies = ["scp", "rsync", "sftp"].iter().any(|c| mentions(&text, c));
    ssh_caps
        .iter()
        .filter(|cap| {
            let host = cap.trim_start_matches(agentbench_core::nodes::SSH_CAP);
            mentions(&text, &format!("ssh {host}")) || (copies && mentions(&text, &format!("{host}:")))
        })
        .cloned()
        .collect()
}

pub const PINNED_PROJECTS: &[(&str, &[&str])] = &[
    ("inference-bench", &[GPU_NVIDIA]),
    ("tvbench", &[GPU_NVIDIA]),
    ("hwmedia", &[GPU]),
    ("diagbench", &[GPU_NVIDIA]),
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

pub fn soft_work(title: &str, labels: &[String]) -> bool {
    const SOFT: [&str; 6] = ["docs", "doc", "documentation", "ci", "test", "tests"];
    let lower = title.to_ascii_lowercase();
    let mut tokens: Vec<String> = lower.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(String::from).collect();
    tokens.extend(labels.iter().map(|l| l.to_ascii_lowercase()));
    tokens.iter().any(|t| SOFT.contains(&t.as_str()))
}

pub fn names_gpu_command(text: &str) -> bool {
    ["gpu-run", "nvidia-smi", "ncu", "nsys", "nvcc", "waiting-gpu"].iter().any(|k| mentions(text, k))
}

pub fn code_spans(body: &str) -> String {
    body.split('`').enumerate().filter(|(i, _)| i % 2 == 1).map(|(_, s)| s).collect::<Vec<_>>().join("\n")
}

pub fn derive(title: &str, body: &str, labels: &[String], project: &str, project_needs: Option<&[String]>) -> Vec<String> {
    let focus = format!("{title}\n{}\n{}", code_spans(body), labels.join("\n")).to_ascii_lowercase();
    let text = format!("{title}\n{body}\n{}", labels.join("\n")).to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut add = |n: &str| {
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    };
    for rule in RULES {
        if rule.commands.iter().any(|k| mentions(&text, k)) || rule.words.iter().any(|k| mentions(&focus, k)) {
            rule.needs.iter().for_each(|n| add(n));
        }
    }
    if code_spans(body).lines().any(|l| l.trim() == "/core") {
        add(CORE_DISK);
    }
    let gpu_command = names_gpu_command(&text);
    let labelled = labels.iter().filter_map(|l| agentbench_core::nodes::gpu_need(l.to_ascii_lowercase().strip_prefix("needs:")?));
    let explicit: Vec<&str> = project_needs.into_iter().flatten().map(String::as_str).chain(labelled).collect();
    let kind_named = explicit.iter().any(|n| n.starts_with("gpu:"));
    if project.eq_ignore_ascii_case("inference-bench") && mentions(&focus, "perf") && !(soft_work(title, labels) && !gpu_command) {
        add(GPU_NVIDIA);
        add(GPU_RUN);
    }
    if !project_needs.is_some_and(<[String]>::is_empty)
        && !docs_only(title, labels)
        && !(project.eq_ignore_ascii_case("inference-bench") && soft_work(title, labels) && !gpu_command)
        && let Some((_, pinned)) = PINNED_PROJECTS.iter().find(|(name, _)| name.eq_ignore_ascii_case(project))
    {
        pinned.iter().filter(|n| !(kind_named && n.starts_with(GPU))).for_each(|n| add(n));
    }
    explicit.iter().for_each(|n| add(n));
    if out.iter().any(|n| n.starts_with("gpu:")) {
        out.retain(|n| n != GPU);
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
        let n = agentbench_core::nodes::gpu_need(&n).map_or(n, str::to_string);
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

pub fn set_project_needs(store: &Store, project: Id, raw: &str) -> Result<Vec<String>, String> {
    let list = parse_list(raw);
    if let Some(bad) = list.iter().find(|n| !crate::probe::all().any(|c| c == n.as_str())) {
        return Err(format!("{bad} is not a capability; the known ones are {}", crate::probe::all().collect::<Vec<_>>().join(", ")));
    }
    store.set_setting(&project_needs_key(project), &list.join(",")).map_err(|e| e.0)?;
    Ok(list)
}

pub fn of_issue(store: &Store, issue: &Issue) -> Vec<String> {
    of_issues(store, std::slice::from_ref(issue)).pop().unwrap_or_default()
}

pub fn of_issues(store: &Store, issues: &[Issue]) -> Vec<Vec<String>> {
    let ssh_caps = crate::probe::ssh_caps(&crate::probe::Root::system());
    let mut per_project: std::collections::HashMap<agentbench_core::Id, (String, Option<Vec<String>>)> = std::collections::HashMap::new();
    issues
        .iter()
        .map(|issue| {
            let (project, set) = per_project.entry(issue.project_id).or_insert_with(|| {
                (store.project(issue.project_id).map(|p| p.name).unwrap_or_default(), project_needs(store, issue.project_id))
            });
            let mut needs = derive(&issue.title, &issue.body, &issue.labels, project, set.as_deref());
            needs.extend(ssh_needs(&format!("{}\n{}", issue.title, issue.body), &ssh_caps));
            needs
        })
        .collect()
}

pub fn node_refusal(node: &agentbench_core::nodes::Node, wanted: &[String]) -> Option<String> {
    let lacking: Vec<&str> = wanted.iter().map(String::as_str).filter(|w| !node.caps.iter().any(|c| c == w)).collect();
    let how: Vec<String> = lacking.iter().filter_map(|c| agentbench_core::nodes::setup_of(c).map(|how| format!("{c}: {how}"))).collect();
    let has = if lacking.iter().any(|c| c.starts_with(GPU)) && !node.gpus.is_empty() { format!(" (its GPUs: {})", node.gpus.join(", ")) } else { String::new() };
    (!lacking.is_empty()).then(|| format!("node {} lacks {}{has}; pass force: true to place it there anyway. To set it up on the node, {}", node.name, lacking.join(", "), how.join("; ")))
}

pub fn unplaceable_key(issue: Id, node: Id) -> String {
    format!("unplaceable_{issue}_{node}")
}

pub fn unplaceable(store: &Store, issue: Id, node: Id) -> Option<String> {
    store.setting(&unplaceable_key(issue, node)).ok().flatten().filter(|v| !v.is_empty())
}

const MISSING_PHRASES: &[&str] = &["no gpu", "not installed", "no such file", "not on this node", "no android sdk", "command not found", "has no gpu", "no nvidia", "no fonts", "cannot find a font"];

const CAP_WORDS: &[(&[&str], &str)] = &[
    (&["gpu", "cuda", "nvidia", "nvcc", "ncu", "gpu-run"], GPU),
    (&["android", "emulator", "adb"], ANDROID),
    (&["font", "fonts"], FONTS),
    (&["/mnt/data"], DATA_DISK),
    (&["/core"], CORE_DISK),
    (&["ssh mac", "macbook"], MAC_SSH),
    (&["ssh win"], WIN_SSH),
    (&["sway", "grim"], DISPLAY_TOOLS),
];

pub fn without_summary_blocks(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    loop {
        let found = ["<analysis>", "<summary>"].iter().filter_map(|t| rest.find(t).map(|i| (i, *t))).min_by_key(|(i, _)| *i);
        let Some((at, open)) = found else { break };
        let close = if open == "<analysis>" { "</analysis>" } else { "</summary>" };
        out.push_str(&rest[..at]);
        let Some(end) = rest[at..].find(close) else { rest = &rest[at..]; break };
        rest = &rest[at + end + close.len()..];
    }
    out.push_str(rest);
    out
}

pub fn missing_from_reply(reply: &str, issue_text: &str) -> Vec<String> {
    if agentbench_core::notice::compaction_dump(reply) {
        return Vec::new();
    }
    let text = without_summary_blocks(reply);
    let lower = text.to_ascii_lowercase();
    if !MISSING_PHRASES.iter().any(|p| lower.contains(p)) {
        return Vec::new();
    }
    let issue = issue_text.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    for (words, cap) in CAP_WORDS {
        if *cap == FONTS {
            continue;
        }
        let said = words.iter().any(|w| mentions(&lower, w));
        let named = words.iter().any(|w| mentions(&issue, w));
        let nvidia = *cap == GPU && ["cuda", "nvidia", "nvcc", "ncu"].iter().any(|w| mentions(&lower, w));
        let cap = if nvidia { GPU_NVIDIA } else { cap };
        if said && named && !out.iter().any(|o| o == cap) {
            out.push(cap.to_string());
        }
    }
    out
}

pub fn fonts_missing_from_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    MISSING_PHRASES.iter().any(|p| lower.contains(p)) && ["font", "fonts"].iter().any(|w| mentions(&lower, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(title: &str, body: &str) -> Vec<String> {
        derive(title, body, &[], "agentbench", None)
    }

    #[test]
    fn gpu_keywords_need_gpu_and_the_lock_helper() {
        assert_eq!(d("profile the kernel", "run it with gpu-run any"), [GPU_NVIDIA, GPU_RUN]);
        assert_eq!(d("needs CUDA", ""), [GPU_NVIDIA, GPU_RUN]);
        assert!(d("x", "the GPU and CUDA are described in a plain sentence").is_empty());
        assert_eq!(d("x", "run `CUDA` on"), [GPU_NVIDIA, GPU_RUN]);
        let with_label = derive("x", "", &["waiting-gpu".to_string()], "agentbench", None);
        assert_eq!(with_label, [GPU_NVIDIA, GPU_RUN]);
    }

    #[test]
    fn each_command_a_node_runs_itself_needs_that_tool_or_login_there() {
        for (body, want) in [
            ("read it with gh pr view 4", vec![GH_AUTH]),
            ("run `gh`", vec![GH_AUTH]),
            ("start it with docker compose up", vec![DOCKER]),
            ("kubectl get pods", vec![KUBECTL]),
            ("helm upgrade the chart", vec![HELM, KUBECTL]),
            ("virsh list", vec![VIRSH]),
            ("a ghost in the shell at the helm, highlight it", vec![]),
        ] {
            assert_eq!(d("x", body), want, "{body}");
        }
        let hosts = ["ssh:spark".to_string(), "ssh:winamd".to_string()];
        assert_eq!(ssh_needs("measure over ssh spark", &hosts), ["ssh:spark"]);
        assert_eq!(ssh_needs("scp it to winamd:/tmp", &hosts), ["ssh:winamd"]);
        assert!(ssh_needs("a spark: refactor the parser over ssh access", &hosts).is_empty());
    }

    #[test]
    fn a_store_with_the_old_proxy_settings_still_opens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let store = Store::open(&path).unwrap();
        for (key, value) in [("node_proxy_commands", "gh ssh docker"), ("node_proxy_path", "/old/bin"), ("node_proxy_memory_dir", "/old/memory"), ("node_proxy_calls:1", "12")] {
            store.set_setting(key, value).unwrap();
        }
        drop(store);
        let store = Store::open(&path).unwrap();
        assert_eq!(store.setting("node_proxy_commands").unwrap().as_deref(), Some("gh ssh docker"));
        assert!(store.issues().unwrap().is_empty());
    }

    #[test]
    fn work_for_gh_or_docker_goes_only_to_a_host_that_has_it() {
        let node = |name: &str, caps: &[&str]| agentbench_core::nodes::Node { name: name.into(), caps: caps.iter().map(|c| c.to_string()).collect(), ..Default::default() };
        let wanted = d("triage", "use gh issue list, then docker run");
        assert_eq!(node_refusal(&node("set-up", &[GH_AUTH, DOCKER]), &wanted), None);
        let why = node_refusal(&node("bare", &[DOCKER]), &wanted).unwrap();
        assert!(why.contains("lacks gh_auth") && why.contains("`gh auth login`"), "{why}");
    }

    #[test]
    fn a_named_gpu_kind_replaces_the_pin_and_the_refusal_names_it_and_the_cards() {
        let amd = ["needs:amd".to_string()];
        assert_eq!(derive("fix the loader", "", &amd, "tvbench", None), ["gpu:amd"]);
        assert_eq!(derive("fix it", "", &[], "hwmedia", Some(&parse_list("intel"))), ["gpu:intel"]);
        assert_eq!(parse_list("cuda, render, gpu:amd"), ["gpu:nvidia", "gpu", "gpu:amd"]);
        let i9 = agentbench_core::nodes::Node { name: "i9".into(), caps: vec!["gpu".into(), "gpu:intel".into()], gpus: vec!["Intel GPU 8086:a780".into()], ..Default::default() };
        assert_eq!(node_refusal(&i9, &derive("test decode", "", &[], "hwmedia", None)), None);
        let why = node_refusal(&i9, &derive("run `nvidia-smi`", "", &[], "x", None)).unwrap();
        assert!(why.starts_with("node i9 lacks gpu:nvidia, gpu_run (its GPUs: Intel GPU 8086:a780)") && why.contains("fit an NVIDIA card"), "{why}");
    }

    #[test]
    fn a_reply_missing_nvidia_keeps_the_other_gpus_of_the_node() {
        assert_eq!(missing_from_reply("BLOCKED this node has no NVIDIA GPU", "decode on the GPU"), [GPU_NVIDIA]);
        assert_eq!(missing_from_reply("BLOCKED this node has no GPU", "decode on the GPU"), [GPU]);
    }

    #[test]
    fn profilers_also_need_the_cuda_tools() {
        assert_eq!(d("ncu report", ""), [GPU_NVIDIA, GPU_RUN, CUDA_TOOLS]);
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
        assert_eq!(d("put it under `/core/models`", ""), [CORE_DISK]);
        assert!(d("x", "an io stall from /core halves the cap").is_empty());
        assert!(d("an io stall from /core halves the cap", "").is_empty());
        assert_eq!(d("x", "weights live on `/core`"), [CORE_DISK]);
        assert_eq!(d("x", "CARGO_TARGET_DIR=`/mnt/data/cargo-target/x`"), [DATA_DISK]);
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
        assert_eq!(derive("perf regression", "", &[], "inference-bench", Some(&[])), [GPU_NVIDIA, GPU_RUN]);
        assert!(derive("perf regression", "", &[], "agentbench", None).is_empty());
    }

    #[test]
    fn soft_work_on_inference_bench_is_not_pinned_unless_it_names_a_gpu_command() {
        assert!(derive("Master is red: docs_links fails", "paths in docs/perf/basalt.md", &[], "inference-bench", None).is_empty());
        assert!(derive("CI is red", "perf job", &[], "inference-bench", None).is_empty());
        assert!(derive("x", "a perf test", &["test".to_string()], "inference-bench", None).is_empty());
        assert_eq!(derive("CI perf", "run `gpu-run any -- bench`", &[], "inference-bench", None), [GPU_NVIDIA, GPU_RUN]);
        assert_eq!(derive("Decode is slow", "", &[], "inference-bench", None), [GPU_NVIDIA]);
    }

    #[test]
    fn a_pinned_project_needs_its_caps_unless_the_issue_is_docs_only() {
        assert_eq!(derive("fix the loader", "", &[], "tvbench", None), [GPU_NVIDIA]);
        assert!(derive("docs: describe the loader", "", &[], "tvbench", None).is_empty());
        assert!(derive("fix the loader", "", &["docs".to_string()], "diagbench", None).is_empty());
    }

    #[test]
    fn a_follow_up_with_no_gpu_word_still_needs_the_gpu_under_a_gh_auth_setting() {
        let set = [GH_AUTH.to_string()];
        let title = "V4.1 Flash decode: raise the expert hit rate on fresh text, or compute the missed experts on the CPU";
        let body = "Measured in #4471 at tp=2, 512k context: 18.7 ms of a 45 ms step is one rank waiting.\n\nDone: fresh text decode within 20% of the repeated prompt figure, same tokens.";
        let got = derive(title, body, &[], "inference-bench", Some(&set));
        assert_eq!(got, [GPU_NVIDIA, GH_AUTH]);
        let i9 = agentbench_core::nodes::Node { name: "i9".into(), caps: vec![GH_AUTH.into(), GPU.into(), "gpu:intel".into()], ..Default::default() };
        assert!(node_refusal(&i9, &got).unwrap().contains("lacks gpu:nvidia"));
    }

    #[test]
    fn a_project_setting_keeps_the_gpu_pin_of_every_pinned_project() {
        let set = [GH_AUTH.to_string()];
        let title = "The engine cannot run tensor parallel: make tp=2 load and serve";
        let body = "Tests with virtual ranks on one GPU. Then measure decode and prefill on both cards.";
        for (project, pinned) in PINNED_PROJECTS {
            let got = derive(title, body, &[], project, Some(&set));
            assert!(pinned.iter().all(|p| got.iter().any(|g| g == p)), "{project}: {got:?}");
            assert!(got.iter().any(|g| g == GH_AUTH), "{project}: {got:?}");
        }
    }

    #[test]
    fn a_project_setting_adds_to_the_pin_and_an_empty_one_clears_it() {
        let set = ["fonts".to_string()];
        assert_eq!(derive("fix the loader", "", &[], "tvbench", Some(&set)), [GPU_NVIDIA, FONTS]);
        assert_eq!(derive("docs: the loader", "", &[], "tvbench", Some(&set)), [FONTS]);
        assert_eq!(derive("fix the loader", "", &[], "tvbench", Some(&[])), Vec::<String>::new());
        assert_eq!(derive("gpu-run it", "", &[], "x", Some(&set)), [GPU_NVIDIA, GPU_RUN, FONTS]);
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
    #[ignore]
    fn live_report_on_this_host_and_a_copy_of_the_store() {
        println!("REAL PROBE: {:?}", crate::probe::system_caps());
        let path = std::env::var("AB_COPY").unwrap();
        let store = Store::open(std::path::Path::new(&path)).unwrap();
        let names: std::collections::HashMap<Id, String> = store.projects().unwrap().into_iter().map(|p| (p.id, p.name)).collect();
        let mut issues = store.issues().unwrap();
        issues.sort_by_key(|i| std::cmp::Reverse(i.id));
        let last: Vec<_> = issues.into_iter().take(60).collect();
        let mut pinned = 0;
        let mut shown = 0;
        for i in &last {
            let project = names.get(&i.project_id).cloned().unwrap_or_default();
            let got = derive(&i.title, &i.body, &i.labels, &project, Some(&[]));
            let with_pins = derive(&i.title, &i.body, &i.labels, &project, None);
            if got.is_empty() && !with_pins.is_empty() {
                println!("PROJECT PIN #{} [{project}] {:?}", i.id, i.title);
            }
            if !got.is_empty() {
                pinned += 1;
                if shown < 10 {
                    shown += 1;
                    let text = format!("{} {}", i.title, i.body).to_ascii_lowercase();
                    let hit: Vec<&str> = RULES.iter().flat_map(|r| r.commands.iter().chain(r.words.iter()).copied()).filter(|k| mentions(&text, k)).collect();
                    println!("PINNED #{} [{project}] {:?} -> {got:?} via {hit:?}", i.id, i.title);
                }
            }
        }
        println!("CORPUS: {pinned} of {} pinned", last.len());
    }

    #[test]
    fn three_real_shaped_issues_are_placed_on_the_capable_node_or_the_primary_never_the_i9() {
        use crate::placement::{Candidate, Need, Outcome, place};
        let host = |name: &str, node: Option<Id>, caps: &[&str]| Candidate {
            node,
            name: name.into(),
            os: "linux".into(),
            gpu: false,
            online: true,
            barred: false,
            state: agentbench_core::PressureState::Ok,
            reason: String::new(),
            mem_available: Some(40 << 30),
            largest_worker: Some(4 << 30),
            running: 0,
            cap: 4,
            has_clone: true,
            caps: caps.iter().map(|c| c.to_string()).collect(),
        };
        let all: Vec<&str> = crate::probe::all().collect();
        let capable = host("capable", Some(1), &all);
        let i9 = host("i9", Some(2), &["gh_auth"]);
        let hosts = [capable, i9];
        let cases = [
            ("inference-bench", "Decode attention perf", "Profile with `gpu-run any -- ncu` and compare to the baseline", Outcome::Node(1)),
            ("agentbench", "Quota timer on mobile", "Check it in the `Android emulator` with `adb`", Outcome::Node(1)),
            ("agentbench", "docs: describe the node caps", "Explain the GPU and CUDA caps in plain words", Outcome::Node(1)),
        ];
        for (project, title, body, _) in &cases {
            let needs: Vec<Need> = derive(title, body, &[], project, None).into_iter().map(Need::Cap).collect();
            let got = place(&hosts, &needs, Some(1));
            println!("PLACE [{project}] {title:?} needs {needs:?} -> {got:?}");
            if needs.is_empty() {
                assert_eq!(got, Outcome::Node(2), "a job that needs nothing may take the i9");
            } else {
                assert_eq!(got, Outcome::Node(1), "{title}");
            }
        }
    }

    #[test]
    fn a_reply_naming_a_missing_tool_the_issue_uses_yields_the_cap() {
        let issue = "profile with ncu on the GPU and run the Android emulator";
        assert_eq!(missing_from_reply("BLOCKED #1 this node has no GPU", issue), [GPU]);
        assert_eq!(missing_from_reply("adb: command not found", issue), [ANDROID]);
        assert!(missing_from_reply("BLOCKED #1 needs the API token", issue).is_empty());
        assert!(missing_from_reply("no GPU here", "rename a field").is_empty());
    }

    #[test]
    fn a_compaction_summary_reply_is_never_read_as_a_missing_cap() {
        let issue = "profile with ncu on the GPU and run the Android emulator";
        let summary = "<analysis>\nthe worker read the font loader\n</analysis>\n<summary>\nthe fonts are not installed, no fonts on this node, no GPU either\n</summary>";
        assert!(missing_from_reply(summary, issue).is_empty());
        assert!(missing_from_reply(summary, "render the fonts").is_empty());
        assert!(missing_from_reply(&format!("{}\n\nthe fonts are not installed", agentbench_core::SUMMARY_PREAMBLE), "render the fonts").is_empty());
    }

    #[test]
    fn fonts_are_only_missing_from_a_tool_or_runtime_error_never_a_reply() {
        assert!(missing_from_reply("BLOCKED #1 this node has no fonts installed", "render the app fonts").is_empty());
        assert!(missing_from_reply("cannot find a font, the test harness panics", "kittest screenshots").is_empty());
        assert!(fonts_missing_from_error("egui_kittest panicked: no fonts installed"));
        assert!(fonts_missing_from_error("Error: cannot find a font for DejaVu\nnot installed"));
        assert!(!fonts_missing_from_error("cargo build finished"));
        assert!(!fonts_missing_from_error("warning: font file is large"));
    }
}
