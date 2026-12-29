use crate::store::Store;
use crate::tools::StoreApi;
use agentbench_core::nodes::{Frame, Wire};
use agentbench_core::{Entry, Id, Risky, SessionStatus};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use std::sync::LazyLock;
use crate::proxy_policy::{Class, vet};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const COMMANDS_SETTING: &str = "node_proxy_commands";
pub const PATH_SETTING: &str = "node_proxy_path";
pub const MEMORY_SETTING: &str = "node_proxy_memory_dir";
pub const OUT_CAP: usize = agentbench_core::nodes::MAX_FRAME / 16;
pub const TIMEOUT: Duration = Duration::from_secs(agent_core::local::MAX_TIMEOUT);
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

const BYTE_ESCAPE: u32 = 0xE000;

static BASE64_RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9+/]{64,}={0,2}").unwrap());

fn is_media(bytes: &[u8]) -> bool {
    use infer::MatcherType::{Audio, Image, Video};
    infer::get(bytes).is_some_and(|k| matches!(k.matcher_type(), Image | Video | Audio))
}

fn base64_end(text: &str, start: usize, end: usize) -> usize {
    let width = end - start;
    let mut end = end;
    loop {
        let rest = &text[end..];
        let Some(next) = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n')) else { return end };
        let line = next.split(['\r', '\n']).next().unwrap_or_default();
        let encoded = line.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b));
        if line.is_empty() || line.len() > width || line.len() % 4 != 0 || !encoded {
            return end;
        }
        end = text.len() - next.len() + line.len();
        if line.len() < width {
            return end;
        }
    }
}

fn scrubbed_around_media(text: &str) -> String {
    let mut out = String::new();
    let mut done = 0;
    for run in BASE64_RUN.find_iter(text) {
        if run.start() < done || !STANDARD.decode(&run.as_str()[..64]).is_ok_and(|head| is_media(&head)) {
            continue;
        }
        let end = base64_end(text, run.start(), run.end());
        out.push_str(&crate::compact::scrub(&text[done..run.start()]).0);
        out.push_str(&text[run.start()..end]);
        done = end;
    }
    out.push_str(&crate::compact::scrub(&text[done..]).0);
    out
}

fn scrubbed(bytes: &[u8]) -> Vec<u8> {
    if std::str::from_utf8(bytes).is_err() && is_media(bytes) {
        return bytes.to_vec();
    }
    let as_text: String = bytes
        .iter()
        .filter_map(|&b| if b.is_ascii() { Some(b as char) } else { char::from_u32(BYTE_ESCAPE + u32::from(b)) })
        .collect();
    let mut utf8 = [0u8; 4];
    scrubbed_around_media(&as_text)
        .chars()
        .flat_map(|c| match u32::from(c).checked_sub(BYTE_ESCAPE).and_then(|b| u8::try_from(b).ok()) {
            Some(byte) => vec![byte],
            None => c.encode_utf8(&mut utf8).as_bytes().to_vec(),
        })
        .collect()
}

struct Kept {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    cap: usize,
    dropped: usize,
}

impl Kept {
    fn new(cap: usize) -> Kept {
        Kept { head: Vec::new(), tail: VecDeque::new(), cap, dropped: 0 }
    }

    fn push(&mut self, bytes: &[u8]) {
        let (head, rest) = bytes.split_at(bytes.len().min(self.cap / 2 - self.head.len()));
        self.head.extend_from_slice(head);
        self.tail.extend(rest);
        let over = self.tail.len().saturating_sub(self.cap - self.cap / 2);
        self.tail.drain(..over);
        self.dropped += over;
    }

    fn finish(mut self) -> (Vec<u8>, Option<String>) {
        let tail = self.tail.make_contiguous();
        if self.dropped == 0 {
            self.head.extend_from_slice(tail);
            return (self.head, None);
        }
        let boundary = |b: &u8| *b == b'\n';
        let end = self.head.iter().rposition(boundary).map_or(self.head.len(), |i| i + 1);
        let start = tail.iter().position(boundary).map_or(0, |i| i + 1);
        let cut = self.dropped + (self.head.len() - end) + start;
        let note = format!("[output truncated by the proxy: {cut} bytes left out of the middle, the start and the end are kept]\n");
        self.head.truncate(end);
        self.head.extend_from_slice(note.as_bytes());
        self.head.extend_from_slice(&tail[start..]);
        (self.head, Some(note))
    }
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
        Ok(bytes) if dir.join(file).is_file() => Reply { exit: 0, err: String::new(), out: scrubbed(&bytes) },
        _ => Reply { exit: 1, err: format!("no memory note named {file}\n"), out: Vec::new() },
    }
}

async fn read_limited<R: AsyncReadExt + Unpin>(mut r: R, cap: usize) -> (Vec<u8>, Option<String>) {
    let mut kept = Kept::new(cap);
    let mut chunk = [0u8; 8192];
    while let Ok(n) = r.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        kept.push(&chunk[..n]);
    }
    kept.finish()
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
    let out = tokio::spawn(async move { read_limited(out.unwrap(), OUT_CAP).await });
    let err = tokio::spawn(async move { read_limited(err.unwrap(), OUT_CAP).await });
    let status = tokio::time::timeout(TIMEOUT, child.wait()).await;
    let (exit, note) = match status {
        Ok(Ok(s)) => (s.code().unwrap_or(128), String::new()),
        Ok(Err(e)) => (125, format!("{e}\n")),
        Err(_) => {
            let _ = child.kill().await;
            (124, format!("{name} ran past the proxy limit of {} seconds and was stopped\n", TIMEOUT.as_secs()))
        }
    };
    let (out, cut) = out.await.unwrap_or_default();
    let (err, _) = err.await.unwrap_or_default();
    let err = format!("{}{}{note}", String::from_utf8_lossy(&scrubbed(&err)), cut.unwrap_or_default());
    Reply { exit, err, out: scrubbed(&out) }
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
    async fn a_long_ci_log_comes_back_whole_to_its_last_line() {
        let r = rig().await;
        script(&r.bin, "gh", "yes 'compiling a crate' | head -n 30000; echo 'test the_failing_one ... FAILED'");
        let got = r.ask("gh", &["run", "view", "--log"]).await;
        assert_eq!(got.exit, 0);
        assert_eq!(got.out.len(), 30000 * 18 + 32);
        assert!(got.out.ends_with(b"the_failing_one ... FAILED\n"));
    }

    #[tokio::test]
    async fn output_past_the_cap_keeps_its_start_and_end_on_whole_lines() {
        let log: String = (0..5000).map(|i| format!("line {i:04}\n")).collect();
        let (out, note) = read_limited(log.as_bytes(), 105).await;
        let note = note.unwrap();
        let text = String::from_utf8(out).unwrap();
        let (start, end) = text.split_once(&note).unwrap();
        assert_eq!(start, &log[..50]);
        assert_eq!(end, &log[log.len() - 50..]);
        assert!(note.contains(&format!("{} bytes left out", log.len() - 100)), "{note}");
        let (whole, none) = read_limited(log.as_bytes(), log.len()).await;
        assert_eq!((whole.as_slice(), none), (log.as_bytes(), None));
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
    async fn pictures_and_other_binary_output_come_back_byte_for_byte() {
        let r = rig().await;
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend((0..=255u8).cycle().take(4096));
        png.extend_from_slice(b" Aa1Bb2Cc3Dd4Ee5Ff6Gg7Hh8Ii9Jj0Kk1Ll2Mm ");
        let mut jpg = b"\xff\xd8\xff\xe0".to_vec();
        jpg.extend((0..3000u32).map(|i| (i * 7919 % 251) as u8));
        let encoded = STANDARD.encode(&jpg);
        let wrapped = encoded.as_bytes().chunks(76).collect::<Vec<_>>().join(&b'\n');
        let listed = [b"-rw-r--r--  1 kieran  wheel  66136 29 Dec 20:29 /tmp/zg-home.jpg\n".as_slice(), &wrapped, b"\ndone\n"].concat();
        let binary: Vec<u8> = (0..=255u8).collect();
        for (what, bytes) in [("png", png), ("jpg", jpg), ("base64", encoded.into_bytes()), ("wrapped base64", wrapped), ("listing then base64", listed), ("binary", binary)] {
            let file = r.bin.join("sent");
            script(&r.bin, "ssh", &format!("cat {}", file.display()));
            std::fs::write(&file, &bytes).unwrap();
            let got = r.ask("ssh", &["mac", "cat shot"]).await;
            assert_eq!(got.exit, 0, "{what}: {}", got.err);
            assert!(got.out == bytes, "{what}: {} bytes came back for {}", got.out.len(), bytes.len());
        }
    }

    #[test]
    fn a_token_beside_bytes_that_are_not_text_is_still_scrubbed() {
        let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let mut body = b"\xff\xfe \xc3".to_vec();
        body.extend_from_slice(token.as_bytes());
        body.extend_from_slice(b"\x80 end \xf0\n");
        body.extend_from_slice(STANDARD.encode([b"\x89PNG\r\n\x1a\n".as_slice(), &[7u8; 100]].concat()).as_bytes());
        body.extend_from_slice(format!("\n{token}\n").as_bytes());
        let out = scrubbed(&body);
        assert!(!out.windows(token.len()).any(|w| w == token.as_bytes()));
        assert!(out.starts_with(b"\xff\xfe \xc3[secret"), "{out:?}");
        assert!(out.windows(8).any(|w| w == b"\x80 end \xf0\n"), "{out:?}");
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
