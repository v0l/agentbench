use crate::store::Store;
use crate::tools::StoreApi;
use agentbench_core::nodes::{Frame, Wire};
use agentbench_core::{Entry, Id, Risky, SessionStatus};
use crate::proxy_policy::{Class, vet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const COMMANDS_SETTING: &str = "node_proxy_commands";
pub const PATH_SETTING: &str = "node_proxy_path";
pub const MEMORY_SETTING: &str = "node_proxy_memory_dir";
pub const OUT_CAP: usize = 256 * 1024;
pub const TIMEOUT: Duration = Duration::from_secs(120);
const REFUSED: i32 = 126;

const CREDENTIAL_WORDS: &[&str] = &["secret", "pw", "wallet", "token", "key", "password", "credential"];

pub fn allowlist(store: &Store) -> Vec<String> {
    match store.setting(COMMANDS_SETTING).ok().flatten() {
        Some(list) => list.split([',', ' ', '\n']).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).collect(),
        None => agent_core::mirror::PROXY_DEFAULT.iter().map(|s| s.to_string()).collect(),
    }
}

pub fn shim_names(store: &Store) -> Vec<String> {
    let mut names = allowlist(store);
    names.retain(|n| !n.contains('/') && !n.is_empty());
    names.push(agent_core::mirror::MEMORY_SHIM.to_string());
    names.sort();
    names.dedup();
    names
}

fn counter_key(node: Id) -> String {
    format!("node_proxy_calls:{node}")
}

pub fn calls(store: &Store, node: Id) -> u64 {
    store.setting(&counter_key(node)).ok().flatten().and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn count(store: &Store, node: Id) {
    let _ = store.set_setting(&counter_key(node), &(calls(store, node) + 1).to_string());
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Reply {
    pub exit: i32,
    pub err: String,
    pub out: Vec<u8>,
}

impl Reply {
    fn refused(why: impl Into<String>) -> Reply {
        Reply { exit: REFUSED, err: format!("refused: {}\n", why.into()), out: Vec::new() }
    }

    pub fn frame(self, id: u64) -> Frame {
        Frame::with_tail(Wire::ProxyDone { id, exit: self.exit, err: self.err }, self.out)
    }
}

fn quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+%".contains(c)) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

pub fn command_line(name: &str, args: &[String]) -> String {
    std::iter::once(name).chain(args.iter().map(String::as_str)).map(quote).collect::<Vec<_>>().join(" ")
}

fn scrubbed(bytes: &[u8]) -> Vec<u8> {
    crate::compact::scrub(&String::from_utf8_lossy(bytes)).0.into_bytes()
}

fn capped(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.len() > OUT_CAP {
        bytes.truncate(OUT_CAP);
        bytes.extend_from_slice(format!("\n[output truncated at {OUT_CAP} bytes by the proxy]\n").as_bytes());
    }
    bytes
}

fn memory_dir(store: &Store) -> PathBuf {
    match store.setting(MEMORY_SETTING).ok().flatten() {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => dirs::home_dir().unwrap_or_default().join(".agents").join("memory"),
    }
}

fn readable(name: &str) -> bool {
    let lower = name.to_lowercase();
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && !agent_core::mirror::secret_name(name)
        && !CREDENTIAL_WORDS.iter().any(|w| lower.contains(w))
}

fn read_memory(store: &Store, args: &[String]) -> Reply {
    let dir = memory_dir(store);
    let Some(file) = args.first() else {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| readable(n)).collect())
            .unwrap_or_default();
        names.sort();
        return Reply { exit: 0, err: String::new(), out: format!("{}\n", names.join("\n")).into_bytes() };
    };
    if !readable(file) {
        return Reply::refused(format!("{file} is not a memory note the proxy serves; credentials stay on the primary"));
    }
    match std::fs::read(dir.join(file)) {
        Ok(bytes) if dir.join(file).is_file() => Reply { exit: 0, err: String::new(), out: capped(scrubbed(&bytes)) },
        _ => Reply { exit: 1, err: format!("no memory note named {file}\n"), out: Vec::new() },
    }
}

async fn read_limited<R: AsyncReadExt + Unpin>(mut r: R) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    while let Ok(n) = r.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        if out.len() <= OUT_CAP {
            out.extend_from_slice(&chunk[..n]);
        }
    }
    out
}

async fn run(store: &Store, session: &str, name: &str, args: &[String], stdin: Vec<u8>) -> Reply {
    let scratch = std::env::temp_dir().join("agentbench-proxy").join(session);
    if let Err(e) = std::fs::create_dir_all(&scratch) {
        return Reply { exit: 125, err: format!("no scratch directory: {e}\n"), out: Vec::new() };
    }
    let mut cmd = tokio::process::Command::new(name);
    cmd.args(args).current_dir(&scratch).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    cmd.env_remove("AGENTBENCH_TOKEN");
    if let Some(extra) = store.setting(PATH_SETTING).ok().flatten().filter(|p| !p.is_empty()) {
        cmd.env("PATH", agent_core::mirror::path_with(Path::new(&extra), std::env::var_os("PATH")));
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Reply { exit: 127, err: format!("{name}: could not start on the primary: {e}\n"), out: Vec::new() },
    };
    if let Some(mut pipe) = child.stdin.take() {
        tokio::spawn(async move {
            let _ = pipe.write_all(&stdin).await;
        });
    }
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let out = tokio::spawn(async move { read_limited(out.unwrap()).await });
    let err = tokio::spawn(async move { read_limited(err.unwrap()).await });
    let status = tokio::time::timeout(TIMEOUT, child.wait()).await;
    let (exit, note) = match status {
        Ok(Ok(s)) => (s.code().unwrap_or(128), String::new()),
        Ok(Err(e)) => (125, format!("{e}\n")),
        Err(_) => {
            let _ = child.kill().await;
            (124, format!("{name} ran past the proxy limit of {} seconds and was stopped\n", TIMEOUT.as_secs()))
        }
    };
    let out = out.await.unwrap_or_default();
    let err = err.await.unwrap_or_default();
    let err = format!("{}{note}", String::from_utf8_lossy(&capped(scrubbed(&err))));
    Reply { exit, err, out: capped(scrubbed(&out)) }
}

pub async fn handle(store: &Store, node: Id, session: &str, name: &str, args: Vec<String>, stdin: Vec<u8>) -> Reply {
    let Ok(sid) = session.parse() else { return Reply::refused("the proxy call names no session") };
    let Ok(me) = store.session(sid) else { return Reply::refused("the proxy call names a session this primary does not have") };
    if store.node_of_path(&me.cwd).ok().flatten() != Some(node) {
        return Reply::refused("this session does not run on the node that asked, so the proxy will not run anything for it");
    }
    if !matches!(me.status, SessionStatus::Running | SessionStatus::Waiting) {
        return Reply::refused("the session is not live, so the proxy runs nothing for it");
    }
    let memory = name == agent_core::mirror::MEMORY_SHIM;
    if !memory && !allowlist(store).iter().any(|n| n == name) {
        return Reply::refused(format!("{name} is not on the proxy allowlist ({}); change it with the node_proxy_commands setting on the primary", allowlist(store).join(" ")));
    }
    let line = command_line(name, &args);
    let guards = StoreApi::new(store.clone());
    if let Some(hit) = guards.bash_hit(&me, &line) {
        let mut why = hit.refusal();
        if hit.ask {
            why.push_str(" Ask the user with ask_user first, and only go on with their yes.");
        }
        return Reply::refused(why);
    }
    let (args, class) = if memory {
        (args, Class::Plain)
    } else {
        match vet(name, &args) {
            Ok(v) => (v.args, v.class),
            Err(why) => return Reply::refused(why),
        }
    };
    if class == Class::Mutating {
        let allowed = store
            .project(me.project_id)
            .map(|p| p.allows(crate::autopilot::default_level(store), Risky::Deploy))
            .unwrap_or(false);
        if !allowed {
            return Reply::refused(format!(
                "{line} changes a cluster, a container or a machine, which follows the project's risky action rules: deploy needs full auto with deploy to production switched on. Say in your reply what should run and let the supervisor do it."
            ));
        }
    }
    count(store, node);
    let reply = if memory { read_memory(store, &args) } else { run(store, session, name, &args, stdin).await };
    let _ = store.add_message(sid, &Entry::Notice { text: format!("proxied on the primary for node {node}: {} (exit {})", crate::compact::scrub(&line).0, reply.exit) });
    reply
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::link::tests::{pair, test_worker, until};
    use crate::link::{Links, greet, hello, primary_version, serve};
    use agentbench_core::SessionId;
    use std::os::unix::fs::PermissionsExt;

    struct Rig {
        store: Store,
        session: SessionId,
        outside: SessionId,
        sock: PathBuf,
        tree: PathBuf,
        bin: PathBuf,
        notes: PathBuf,
        node: Id,
        _dir: tempfile::TempDir,
        _home: tempfile::TempDir,
    }

    fn script(bin: &Path, name: &str, body: &str) {
        std::fs::create_dir_all(bin).unwrap();
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    async fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("proj");
        crate::git::testing::repo(&main);
        let store = Store::memory().unwrap();
        let project = crate::projects::add(&store, &main, None, false).unwrap();
        let (token, _) = store.new_node_link("box").unwrap();
        let links = Links::every(Duration::from_secs(2));
        let (mut client, server) = pair().await;
        tokio::spawn(serve(server, store.clone(), links.clone()));
        let w = greet(&mut client, hello(0, &token, "box", primary_version())).await.unwrap();
        let home = tempfile::tempdir().unwrap();
        let worker = test_worker(home.path(), &w.secret, w.node_id);
        tokio::spawn({
            let worker = worker.clone();
            async move { worker.beat(&mut client).await }
        });
        let tree = dir.path().join("node-tree");
        std::fs::create_dir_all(&tree).unwrap();
        let on_node = store.add_node_worktree(project.id, &tree.to_string_lossy(), Some("feat"), None, w.node_id).unwrap();
        let session = store.add_session(on_node.id, "native", "w", None, None).unwrap();
        store.set_status(session.id, SessionStatus::Running).unwrap();
        let local = store.add_session(store.main_worktree(project.id).unwrap().id, "native", "p", None, None).unwrap();
        store.set_status(local.id, SessionStatus::Running).unwrap();
        let sock = agent_native::proxy::socket_for(&home.path().join("agents"));
        assert!(until(|| sock.exists()).await, "the node never opened its proxy socket");
        let bin = dir.path().join("bin");
        store.set_setting(PATH_SETTING, &bin.to_string_lossy()).unwrap();
        let notes = dir.path().join("memory");
        std::fs::create_dir_all(&notes).unwrap();
        store.set_setting(MEMORY_SETTING, &notes.to_string_lossy()).unwrap();
        Rig { store, session: session.id, outside: local.id, sock, tree, bin, notes, node: w.node_id, _dir: dir, _home: home }
    }

    impl Rig {
        async fn ask(&self, name: &str, args: &[&str]) -> agent_native::proxy::Reply {
            self.ask_as(self.session, name, args).await
        }

        async fn ask_as(&self, session: SessionId, name: &str, args: &[&str]) -> agent_native::proxy::Reply {
            let args = args.iter().map(|a| a.to_string()).collect();
            agent_native::proxy::ask(&self.sock, &session.to_string(), name, args, &self.tree.to_string_lossy(), b"in".to_vec()).await.unwrap()
        }

        fn notices(&self) -> Vec<String> {
            self.store
                .messages(self.session, 0)
                .unwrap()
                .into_iter()
                .filter_map(|m| match m.entry {
                    Entry::Notice { text } => Some(text),
                    _ => None,
                })
                .collect()
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_proxied_gh_runs_on_the_primary_and_its_exit_and_output_come_back() {
        let r = rig().await;
        script(&r.bin, "gh", "echo \"primary gh $*\"; echo \"stdin $(cat)\"; echo oops >&2; exit 3");
        let got = r.ask("gh", &["pr", "view", "5"]).await;
        assert_eq!(got.exit, 3);
        assert_eq!(String::from_utf8_lossy(&got.out), "primary gh pr view 5\nstdin in\n");
        assert_eq!(got.err, "oops\n");
        assert_eq!(calls(&r.store, r.node), 1);
        let notices = r.notices();
        assert!(notices.iter().any(|n| n.contains("proxied on the primary") && n.contains("gh pr view 5") && n.contains("exit 3")), "{notices:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stdin_of_many_megabytes_reaches_the_primary_whole() {
        let r = rig().await;
        script(&r.bin, "ssh", "wc -c");
        let file = vec![b'x'; 7 * 1024 * 1024];
        let got = agent_native::proxy::ask(&r.sock, &r.session.to_string(), "ssh", vec!["mac".into(), "wc -c".into()], &r.tree.to_string_lossy(), file).await.unwrap();
        assert_eq!(got.exit, 0, "{}", got.err);
        assert_eq!(String::from_utf8_lossy(&got.out).trim(), (7 * 1024 * 1024).to_string());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_off_the_allowlist_is_refused_with_the_reason() {
        let r = rig().await;
        script(&r.bin, "curl", "echo ran");
        script(&r.bin, "gh", "echo ran");
        let got = r.ask("curl", &["http://example.com"]).await;
        assert_eq!(got.exit, REFUSED);
        assert!(got.out.is_empty());
        assert!(got.err.contains("not on the proxy allowlist") && got.err.contains("gh ssh"), "{}", got.err);
        assert_eq!(calls(&r.store, r.node), 0);
        r.store.set_setting(COMMANDS_SETTING, "gh curl").unwrap();
        assert_eq!(r.ask("curl", &["x"]).await.exit, REFUSED);
        r.store.set_setting(COMMANDS_SETTING, "gh").unwrap();
        assert_eq!(r.ask("gh", &["pr", "view"]).await.exit, 0);
        assert_eq!(r.ask("ssh", &["host"]).await.exit, REFUSED);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_commands_the_issue_asks_for_run_and_the_holes_are_closed_end_to_end() {
        let r = rig().await;
        for n in ["gh", "kubectl", "ssh", "docker"] {
            script(&r.bin, n, "echo \"$0 $*\"");
        }
        for (n, a) in [("gh", vec!["pr", "view", "5"]), ("gh", vec!["run", "view", "9"]), ("gh", vec!["auth", "status"]), ("kubectl", vec!["get", "pods", "-n", "x"]), ("ssh", vec!["host", "uptime"]), ("docker", vec!["ps"])] {
            let got = r.ask(n, &a).await;
            assert_eq!(got.exit, 0, "{n} {a:?}: {}", got.err);
        }
        for (n, a) in [("ssh", vec!["-oProxyCommand=touch /tmp/x", "host"]), ("kubectl", vec!["--kubeconfig", "/tmp/k", "get", "pods"]), ("gh", vec!["auth", "token"]), ("docker", vec!["-H", "tcp://evil", "ps"])] {
            let got = r.ask(n, &a).await;
            assert_eq!(got.exit, REFUSED, "{n} {a:?}");
            assert!(got.out.is_empty());
        }
        let applied = r.ask("kubectl", &["--namespace", "a", "--context", "b", "apply", "-f", "x"]).await;
        assert_eq!(applied.exit, REFUSED);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn token_shaped_output_comes_back_scrubbed_from_every_command() {
        let r = rig().await;
        let secrets = ["ghp_abcdefghijklmnopqrstuvwxyz0123456789", "github_pat_11ABCDEFG0abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQR", "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9abc123XYZ.eyJzdWIiOiIxMjM0NTY3ODkwIn0abc.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV"];
        let body = format!("token: {}\\nauth {}\\nuser-jwt {}\\n-----BEGIN PRIVATE KEY-----\\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC\\n-----END PRIVATE KEY-----\\n", secrets[0], secrets[1], secrets[2]);
        for (name, args) in [("gh", vec!["auth", "status"]), ("kubectl", vec!["config", "view"]), ("docker", vec!["inspect", "c"])] {
            script(&r.bin, name, &format!("printf '{body}'; printf '{body}' >&2"));
            let got = r.ask(name, &args).await;
            let all = format!("{}{}", String::from_utf8_lossy(&got.out), got.err);
            assert_eq!(got.exit, 0, "{name}: {}", got.err);
            for s in secrets {
                assert!(!all.contains(s), "{name} leaked {s}: {all}");
            }
            assert!(!all.contains("MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC") && !all.contains("-----BEGIN PRIVATE"), "{name}: {all}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_guard_refusal_on_the_primary_comes_back_to_the_node_session() {
        let r = rig().await;
        script(&r.bin, "gh", "echo ran");
        let mut rules = crate::guards::load(&r.store).unwrap();
        rules.rules.push(crate::guards::Rule {
            id: "no-repo-delete".into(),
            tools: vec!["bash".into()],
            fields: vec!["command".into()],
            pattern: r"\bgh repo delete\b".into(),
            action: "refuse".into(),
            message: "Never delete a repository.".into(),
            ..Default::default()
        });
        crate::guards::save(&r.store, &rules).unwrap();
        let got = r.ask("gh", &["repo", "delete", "x/y"]).await;
        assert_eq!(got.exit, REFUSED);
        assert!(got.err.contains("no-repo-delete") && got.err.contains("Never delete a repository"), "{}", got.err);
        assert_eq!(calls(&r.store, r.node), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_path_that_exists_only_on_the_node_is_refused_on_the_node_with_the_reason() {
        let r = rig().await;
        script(&r.bin, "kubectl", "echo ran");
        std::fs::write(r.tree.join("deploy.yaml"), "x").unwrap();
        let got = r.ask("kubectl", &["apply", "-f", "./deploy.yaml"]).await;
        assert_eq!(got.exit, 126);
        assert!(got.err.contains("only on this node") && got.err.contains("tool call"), "{}", got.err);
        assert_eq!(calls(&r.store, r.node), 0, "the primary never saw the call");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn output_over_the_cap_is_cut_with_a_note() {
        let r = rig().await;
        script(&r.bin, "gh", "head -c 400000 /dev/zero | tr '\\0' a");
        let got = r.ask("gh", &["api", "big"]).await;
        assert_eq!(got.exit, 0);
        let text = String::from_utf8_lossy(&got.out).into_owned();
        assert!(text.len() < OUT_CAP + 200, "{}", text.len());
        assert!(text.contains("output truncated"), "{}", &text[text.len() - 100..]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_proxy_runs_nothing_for_a_session_on_the_primary_an_unknown_one_or_an_idle_one() {
        let r = rig().await;
        script(&r.bin, "gh", "echo ran");
        let got = r.ask_as(r.outside, "gh", &["pr", "view"]).await;
        assert_eq!(got.exit, REFUSED);
        assert!(got.err.contains("does not run on the node"), "{}", got.err);
        assert_eq!(r.ask_as(SessionId(uuid::Uuid::new_v4()), "gh", &[]).await.exit, REFUSED);
        r.store.set_status(r.session, SessionStatus::Idle).unwrap();
        let idle = r.ask("gh", &["pr", "view"]).await;
        assert!(idle.err.contains("not live"), "{}", idle.err);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_memory_note_read_through_the_proxy_is_scrubbed_and_credentials_are_not_served() {
        let r = rig().await;
        std::fs::write(r.notes.join("deploy.md"), "Deploy notes.\npassword: hunter2hunter2\nauthorization: Bearer abcdefghijklmnop1234567890\nkeep this line\n").unwrap();
        std::fs::write(r.notes.join("wallet.json"), "{\"nwc\": \"nostr+walletconnect://x\"}").unwrap();
        let got = r.ask("agent-memory", &["deploy.md"]).await;
        assert_eq!(got.exit, 0, "{}", got.err);
        let text = String::from_utf8_lossy(&got.out).into_owned();
        assert!(text.contains("keep this line") && !text.contains("hunter2hunter2") && !text.contains("abcdefghijklmnop1234567890"), "{text}");
        let listed = r.ask("agent-memory", &[]).await;
        assert_eq!(String::from_utf8_lossy(&listed.out).trim(), "deploy.md");
        for bad in ["wallet.json", "../deploy.md", "missing.md"] {
            assert_ne!(r.ask("agent-memory", &[bad]).await.exit, 0, "{bad}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cluster_change_follows_the_risky_action_rules() {
        let r = rig().await;
        script(&r.bin, "kubectl", "echo ran");
        let read = r.ask("kubectl", &["get", "pods"]).await;
        assert_eq!(read.exit, 0);
        let write = r.ask("kubectl", &["delete", "pod", "x"]).await;
        assert_eq!(write.exit, REFUSED);
        assert!(write.err.contains("risky action rules"), "{}", write.err);
    }

    #[test]
    fn the_shims_are_the_allowlist_plus_memory_and_never_a_git_push() {
        let store = Store::memory().unwrap();
        let names = shim_names(&store);
        for n in ["gh", "ssh", "scp", "kubectl", "docker", "helm", "virsh", "agent-memory"] {
            assert!(names.contains(&n.to_string()), "{n}");
        }
        assert!(!names.iter().any(|n| n.contains("git")));
        store.set_setting(COMMANDS_SETTING, "gh, ../evil").unwrap();
        assert_eq!(shim_names(&store), vec!["agent-memory", "gh"]);
    }
}
