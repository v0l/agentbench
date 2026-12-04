#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Class {
    Plain,
    Mutating,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Vetted {
    pub args: Vec<String>,
    pub class: Class,
}

pub fn vet(name: &str, args: &[String]) -> Result<Vetted, String> {
    let (class, args) = match name {
        "ssh" => (Class::Plain, ssh(args)?),
        "scp" => (Class::Plain, scp(args)?),
        "gh" => (Class::Plain, gh(args)?),
        "kubectl" => cluster(&KUBECTL, args)?,
        "docker" => cluster(&DOCKER, args)?,
        "helm" => cluster(&HELM, args)?,
        "virsh" => {
            let (class, mut rest) = cluster(&VIRSH, args)?;
            if class == Class::Plain {
                rest.insert(0, "--readonly".into());
            }
            (class, rest)
        }
        other => return Err(format!("{other} has no proxy policy, so the proxy will not run it")),
    };
    Ok(Vetted { args, class })
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

fn plain_word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

fn ssh_option(value: &str) -> Result<(), String> {
    let (key, val) = value.split_once(['=', ' ']).unwrap_or((value, ""));
    let val = val.trim();
    let ok = match lower(key.trim()).as_str() {
        "stricthostkeychecking" => ["yes", "no", "accept-new", "off", "ask"].contains(&lower(val).as_str()),
        "connecttimeout" => !val.is_empty() && val.chars().all(|c| c.is_ascii_digit()),
        "batchmode" => ["yes", "no"].contains(&lower(val).as_str()),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("the ssh option -o {value} is not allowed through the proxy: only StrictHostKeyChecking, ConnectTimeout and BatchMode are, because other options can run programs or read files on the primary"))
    }
}

fn ssh_flag(args: &[String], at: &mut usize, values: &[&str], bools: &[&str], out: &mut Vec<String>, who: &str) -> Result<(), String> {
    let tok = &args[*at];
    let refuse = || Err(format!("the {who} option {tok} is not allowed through the proxy: it can run programs, open files, forward ports or change the login on the primary. Allowed: {}", values.iter().chain(bools).copied().collect::<Vec<_>>().join(" ")));
    if bools.contains(&tok.as_str()) {
        out.push(tok.clone());
        return Ok(());
    }
    if let Some(rest) = tok.strip_prefix("-o") {
        let value = if rest.is_empty() {
            *at += 1;
            args.get(*at).cloned().ok_or("-o needs a value")?
        } else {
            rest.to_string()
        };
        ssh_option(&value)?;
        out.push("-o".into());
        out.push(value);
        return Ok(());
    }
    let Some(flag) = values.iter().find(|v| tok.starts_with(**v)) else { return refuse() };
    let value = if tok.len() > flag.len() {
        tok[flag.len()..].to_string()
    } else {
        *at += 1;
        args.get(*at).cloned().ok_or(format!("{flag} needs a value"))?
    };
    let ok = if *flag == "-l" { plain_word(&value) } else { !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()) };
    if !ok {
        return Err(format!("the value {value} for {flag} is not allowed through the proxy"));
    }
    out.push(flag.to_string());
    out.push(value);
    Ok(())
}

fn ssh(args: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut host = None;
    let mut i = 0;
    while i < args.len() {
        let tok = &args[i];
        if tok.starts_with('-') && tok.len() > 1 {
            ssh_flag(args, &mut i, &["-p", "-l"], &["-4", "-6", "-q", "-T", "-n"], &mut out, "ssh")?;
            i += 1;
            continue;
        }
        if host.is_none() {
            host = Some(tok.clone());
            i += 1;
            continue;
        }
        break;
    }
    let host = host.ok_or("ssh needs a host")?;
    out.push(host);
    if i < args.len() {
        out.push(args[i..].join(" "));
    }
    Ok(out)
}

fn remote_spec(s: &str) -> bool {
    s.split_once(':').is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'))
}

fn scp(args: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let tok = &args[i];
        if tok.starts_with('-') && tok.len() > 1 {
            ssh_flag(args, &mut i, &["-P"], &["-4", "-6", "-q", "-r", "-p"], &mut out, "scp")?;
        } else {
            paths.push(tok.clone());
        }
        i += 1;
    }
    let [a, b] = paths.as_slice() else { return Err("scp through the proxy takes exactly one source and one destination".into()) };
    let local_ok = |s: &String| plain_word(s) && !s.starts_with('-') && !s.starts_with('.');
    let one_remote = remote_spec(a) != remote_spec(b);
    let local = if remote_spec(a) { b } else { a };
    if !one_remote || !local_ok(local) {
        return Err("scp through the proxy copies between one remote host and a plain file name in the proxy scratch directory only: remote to remote copies, paths and node files are refused. Bring file content through a tool call instead.".into());
    }
    out.push(a.clone());
    out.push(b.clone());
    Ok(out)
}

const GH_TOP: &[&str] = &["pr", "issue", "run", "repo", "auth", "workflow", "release", "search", "status", "api", "label"];
const GH_FILE_FLAGS: &[&str] = &["--body-file", "--notes-file", "--input", "--hostname", "--config", "--template"];

fn gh(args: &[String]) -> Result<Vec<String>, String> {
    let Some(top) = args.first() else { return Err("gh needs a command".into()) };
    if !GH_TOP.contains(&top.as_str()) {
        return Err(format!("gh {top} is not allowed through the proxy (aliases, extensions, config, codespaces, keys, secrets and variables stay on the primary). Allowed: {}", GH_TOP.join(" ")));
    }
    let sub = args.get(1).map(String::as_str).unwrap_or("");
    let only = |subs: &[&str]| -> Result<(), String> {
        if subs.contains(&sub) { Ok(()) } else { Err(format!("gh {top} {sub} is not allowed through the proxy; allowed: {}", subs.join(" "))) }
    };
    match top.as_str() {
        "auth" => only(&["status"])?,
        "pr" => only(&["view", "list", "diff", "checks", "status"])?,
        "issue" => only(&["view", "list", "status"])?,
        "run" => only(&["view", "list"])?,
        "workflow" => only(&["view", "list"])?,
        "release" => only(&["view", "list"])?,
        "repo" => only(&["view", "list"])?,
        "label" => only(&["list"])?,
        _ => {}
    }
    let mut i = 1;
    while i < args.len() {
        let tok = args[i].as_str();
        let name = tok.split('=').next().unwrap_or(tok);
        if GH_FILE_FLAGS.contains(&name) {
            return Err(format!("gh {name} reads a file or changes the host on the primary and is not allowed through the proxy"));
        }
        if top == "auth" && tok.starts_with('-') {
            return Err("gh auth status takes no options through the proxy (--show-token would print the login)".into());
        }
        if top == "api" {
            let short_method = tok.starts_with("-X") && !tok.starts_with("--");
            if name == "--method" || short_method {
                let value = if name == "--method" && tok.contains('=') {
                    tok.split_once('=').map(|x| x.1.to_string()).unwrap_or_default()
                } else if short_method && tok.len() > 2 {
                    tok[2..].trim_start_matches('=').to_string()
                } else {
                    i += 1;
                    args.get(i).cloned().unwrap_or_default()
                };
                if !value.eq_ignore_ascii_case("GET") {
                    return Err("gh api writes are not allowed through the proxy: only the GET method is".into());
                }
            } else if ["-f", "-F", "--field", "--raw-field"].contains(&name) || (tok.starts_with("-f") || tok.starts_with("-F")) && !tok.starts_with("--") {
                return Err("gh api with fields is a write and is not allowed through the proxy".into());
            }
        } else if tok == "-F" || (tok.starts_with("-F") && !tok.starts_with("--")) {
            return Err("gh -F reads a file on the primary and is not allowed through the proxy".into());
        }
        i += 1;
    }
    Ok(args.to_vec())
}

struct Cluster {
    name: &'static str,
    reads: &'static [&'static str],
    mutating: &'static [&'static str],
    values: &'static [&'static str],
    bools: &'static [&'static str],
    danger: &'static [&'static str],
    before_verb_refused: bool,
}

const KUBECTL: Cluster = Cluster {
    name: "kubectl",
    reads: &["get", "describe", "logs", "top", "version", "api-resources", "explain", "cluster-info", "config"],
    mutating: &["apply", "delete", "create", "patch", "replace", "scale", "rollout", "set", "edit", "label", "annotate", "drain", "cordon", "uncordon", "taint", "exec", "cp", "run", "expose", "autoscale"],
    values: &["-n", "--namespace", "--context", "--cluster", "-o", "--output", "-l", "--selector", "-c", "--container", "--tail", "--since", "--sort-by", "--field-selector", "--limit", "--request-timeout"],
    bools: &["-A", "--all-namespaces", "--no-headers", "--show-labels", "-p", "--previous", "--timestamps", "--all-containers", "--show-kind", "--ignore-not-found", "--minify", "--client", "--short"],
    danger: &["--kubeconfig", "--server", "-s", "--token", "--as", "--as-group", "--as-uid", "--certificate-authority", "--client-certificate", "--client-key", "--username", "--password", "--insecure-skip-tls-verify", "--tls-server-name", "--cache-dir", "--kustomize", "-k", "--filename", "-f", "--raw", "--template", "--flatten"],
    before_verb_refused: false,
};

const DOCKER: Cluster = Cluster {
    name: "docker",
    reads: &["ps", "images", "logs", "inspect", "version", "info", "stats", "top"],
    mutating: &["run", "exec", "rm", "rmi", "push", "pull", "stop", "kill", "restart", "start", "pause", "unpause", "rename", "commit", "prune", "compose", "create", "build", "cp", "tag", "network", "volume", "system", "image", "container"],
    values: &["--tail", "--since", "--until", "--format", "--filter", "-n", "--last"],
    bools: &["-a", "--all", "-q", "--quiet", "--no-stream", "--no-trunc", "-l", "--latest", "-s", "--size", "--timestamps", "-t"],
    danger: &["-H", "--host", "--context", "--config", "--tls", "--tlsverify", "--tlscacert", "--tlscert", "--tlskey", "--env-file"],
    before_verb_refused: true,
};

const HELM: Cluster = Cluster {
    name: "helm",
    reads: &["list", "status", "get", "history", "version", "show", "search", "repo"],
    mutating: &["install", "upgrade", "uninstall", "rollback", "delete"],
    values: &["-n", "--namespace", "--kube-context", "-o", "--output", "-l", "--selector", "--max", "--revision", "--version"],
    bools: &["-A", "--all-namespaces", "-a", "--all", "--short", "-q", "--quiet"],
    danger: &["--kubeconfig", "--kube-apiserver", "--kube-token", "--kube-as-user", "--kube-as-group", "--kube-ca-file", "--kube-tls-server-name", "--kube-insecure-skip-tls-verify", "-f", "--values", "--set-file", "--registry-config", "--repository-config", "--repository-cache", "--post-renderer", "--plugins"],
    before_verb_refused: false,
};

const VIRSH: Cluster = Cluster {
    name: "virsh",
    reads: &["list", "dominfo", "domstate", "dumpxml", "domifaddr", "version", "nodeinfo"],
    mutating: &["destroy", "undefine", "start", "shutdown", "reboot", "define", "create", "suspend", "resume", "reset", "qemu-agent-command", "qemu-monitor-command"],
    values: &[],
    bools: &["--all", "--inactive", "--name", "--uuid", "--table", "--title", "--readonly", "-r"],
    danger: &["-c", "--connect", "-e", "--escape", "-d", "--debug", "-l", "--log", "-k", "--keepalive-interval"],
    before_verb_refused: false,
};

fn flag_parts(tok: &str) -> (String, Option<String>) {
    if tok.starts_with("--") {
        match tok.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (tok.to_string(), None),
        }
    } else if tok.len() > 2 {
        (tok[..2].to_string(), Some(tok[2..].trim_start_matches('=').to_string()))
    } else {
        (tok.to_string(), None)
    }
}

fn output_ok(value: &str) -> bool {
    let v = lower(value);
    ["wide", "name", "json", "yaml", "table", "short"].contains(&v.as_str()) || v.starts_with("jsonpath=") || v.starts_with("custom-columns=") || v.starts_with("jsonpath-as-json=")
}

fn cluster(c: &Cluster, args: &[String]) -> Result<(Class, Vec<String>), String> {
    let mut verb: Option<String> = None;
    let mut mutating = false;
    let mut words: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let tok = &args[i];
        i += 1;
        if tok == "--" {
            if mutating {
                break;
            }
            return Err(format!("{} -- is not allowed with a read only command through the proxy", c.name));
        }
        if tok.starts_with('-') && tok.len() > 1 {
            let (name, inline) = flag_parts(tok);
            if c.danger.contains(&name.as_str()) {
                return Err(format!("{} {name} points the command at another server, login or file on the primary and is not allowed through the proxy", c.name));
            }
            if verb.is_none() && c.before_verb_refused {
                return Err(format!("{} {tok} before the command is not allowed through the proxy", c.name));
            }
            if mutating {
                continue;
            }
            if c.values.contains(&name.as_str()) {
                let value = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i - 1).cloned().ok_or(format!("{name} needs a value"))?
                    }
                };
                if (name == "-o" || name == "--output") && !output_ok(&value) {
                    return Err(format!("{} output {value} is not allowed through the proxy (it can read files on the primary)", c.name));
                }
                continue;
            }
            if c.bools.contains(&name.as_str()) && inline.is_none_or(|v| tok.starts_with("--") && v.is_empty()) || c.bools.contains(&tok.as_str()) {
                continue;
            }
            return Err(format!("{} {tok} is not a flag the proxy knows, and an unknown flag could carry a value that reaches the primary, so it is refused", c.name));
        }
        match &verb {
            None => {
                if c.mutating.contains(&tok.as_str()) {
                    mutating = true;
                } else if !c.reads.contains(&tok.as_str()) {
                    return Err(format!("{} {tok} is not allowed through the proxy (an unknown command may be a plugin that runs another program on the primary). Read only commands: {}", c.name, c.reads.join(" ")));
                }
                verb = Some(tok.clone());
            }
            Some(_) => words.push(tok.clone()),
        }
    }
    let Some(verb) = verb else { return Err(format!("{} needs a command", c.name)) };
    if !mutating {
        read_only_words(c, &verb, &words)?;
    }
    let class = if mutating { Class::Mutating } else { Class::Plain };
    Ok((class, args.to_vec()))
}

fn read_only_words(c: &Cluster, verb: &str, words: &[String]) -> Result<(), String> {
    if c.name == "kubectl" {
        let secretive = words.iter().flat_map(|w| w.split([',', '/', ':'])).any(|w| ["secret", "secrets"].contains(&lower(w).as_str()));
        if secretive {
            return Err("kubectl on secrets is not allowed through the proxy".into());
        }
        if verb == "config" && !words.first().is_some_and(|w| ["current-context", "view", "get-contexts"].contains(&w.as_str())) {
            return Err("kubectl config through the proxy allows only current-context, view and get-contexts".into());
        }
        if verb == "cluster-info" && words.iter().any(|w| w == "dump") {
            return Err("kubectl cluster-info dump is not allowed through the proxy".into());
        }
    }
    if c.name == "helm" && verb == "repo" && words.first().map(String::as_str) != Some("list") {
        return Err("helm repo through the proxy allows only list".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_string).collect()
    }

    fn refused(name: &str, words: &str) -> String {
        match vet(name, &a(words)) {
            Err(e) => e,
            Ok(v) => panic!("{name} {words} was allowed as {v:?}"),
        }
    }

    fn class(name: &str, words: &str) -> Class {
        vet(name, &a(words)).unwrap_or_else(|e| panic!("{name} {words} refused: {e}")).class
    }

    #[test]
    fn ssh_options_that_run_programs_or_open_paths_are_refused_in_every_spelling() {
        for w in [
            "-o ProxyCommand=x host",
            "-oProxyCommand=x host",
            "-o proxycommand=x host",
            "-oPROXYCOMMAND=x host",
            "-vvoProxyCommand=x host",
            "-o LocalCommand=x -o PermitLocalCommand=yes host",
            "-F /tmp/c host",
            "-S /tmp/s host",
            "-E /tmp/log host",
            "-i /tmp/key host",
            "-J jump host",
            "-W a:1 host",
            "-w 0:0 host",
            "-L 1:a:2 host",
            "-R 1:a:2 host",
            "-D 1080 host",
            "-o Include=/tmp/c host",
            "-o UserKnownHostsFile=/tmp/k host",
            "-v host",
            "host -oProxyCommand=x uptime",
            "host -o ProxyCommand=x",
        ] {
            refused("ssh", w);
        }
    }

    #[test]
    fn scp_programs_and_remote_to_remote_copies_are_refused() {
        for w in ["-S prog a:x out", "-F c a:x out", "-i k a:x out", "-J j a:x out", "a:x b:y", "/etc/passwd a:x", "a:x /tmp/out", "a:x ../out", "-oProxyCommand=x a:x out", "a:x"] {
            refused("scp", w);
        }
        assert!(vet("scp", &a("-P 22 host:/etc/hostname out.txt")).is_ok());
    }

    #[test]
    fn kubectl_global_flags_with_values_do_not_hide_the_verb() {
        for w in [
            "--namespace a --context b apply -f x",
            "-n a --context b delete pod x",
            "--context b exec pod -- sh",
            "foo bar",
            "--namespace=a rollout restart deploy/x",
            "-n a cp a b",
            "run x --image y",
        ] {
            let got = vet("kubectl", &a(w));
            assert!(matches!(&got, Ok(v) if v.class == Class::Mutating) || got.is_err(), "{w}: {got:?}");
        }
        assert_eq!(class("kubectl", "--namespace a --context b get pods"), Class::Plain);
        assert_eq!(class("kubectl", "get pods -n x"), Class::Plain);
        assert_eq!(class("kubectl", "logs pod-1 -c app --tail 20"), Class::Plain);
        assert_eq!(class("kubectl", "config current-context"), Class::Plain);
    }

    #[test]
    fn kubectl_credentials_and_foreign_servers_are_refused() {
        for w in [
            "--kubeconfig /tmp/k get pods",
            "get pods --kubeconfig=/tmp/k",
            "--server https://evil get pods",
            "-s https://evil get pods",
            "--token abc get pods",
            "get pods --as admin",
            "config view --raw",
            "config view --flatten",
            "config set-credentials x",
            "config use-context x",
            "get secrets",
            "get secret/x -o yaml",
            "get pods,secrets",
            "get pods --mystery-flag",
            "get pods -o go-template-file=/etc/passwd",
            "get -f /etc/passwd",
        ] {
            refused("kubectl", w);
        }
    }

    #[test]
    fn docker_connection_flags_are_refused_and_only_read_verbs_are_plain() {
        for w in ["-H tcp://evil ps", "--host=tcp://evil ps", "--context x ps", "--config /tmp/c ps", "ps -H x", "--tlsverify ps"] {
            refused("docker", w);
        }
        for w in ["run -it alpine sh", "exec c sh", "rm c", "compose up"] {
            assert_eq!(class("docker", w), Class::Mutating, "{w}");
        }
        refused("docker", "foo");
        for w in ["ps", "ps -a", "images", "logs c --tail 5", "inspect c", "version", "info", "stats --no-stream", "top c"] {
            assert_eq!(class("docker", w), Class::Plain, "{w}");
        }
        refused("docker", "ps --mystery");
    }

    #[test]
    fn helm_and_virsh_follow_the_same_shape() {
        refused("helm", "--kubeconfig /tmp/k list");
        refused("helm", "list --kube-apiserver https://evil");
        refused("virsh", "-c qemu+ssh://evil/system list");
        refused("virsh", "--connect x list");
        assert_eq!(class("helm", "-n x list"), Class::Plain);
        assert_eq!(class("helm", "repo list"), Class::Plain);
        assert_eq!(class("helm", "install a b"), Class::Mutating);
        refused("helm", "repo add a b");
        assert_eq!(class("virsh", "list --all"), Class::Plain);
        assert_eq!(class("virsh", "qemu-agent-command d x"), Class::Mutating);
        assert_eq!(class("virsh", "destroy d"), Class::Mutating);
        refused("virsh", "dumpxml d --security-info");
        let ro = vet("virsh", &a("list")).unwrap();
        assert_eq!(ro.args[0], "--readonly");
    }

    #[test]
    fn gh_login_extension_and_write_forms_are_refused() {
        for w in [
            "alias set x y",
            "extension install x",
            "config set x y",
            "auth token",
            "auth login",
            "auth refresh",
            "auth status --show-token",
            "auth status -t",
            "codespace ssh",
            "ssh-key add",
            "gpg-key add",
            "secret set X",
            "variable set X",
            "workflow run x",
            "repo delete a/b",
            "release delete v1",
            "api -X POST /repos/a/b",
            "api --method DELETE /x",
            "api -XPATCH /x",
            "api --method=PUT /x",
            "api /x --input f",
            "api /x -f a=b",
            "api /x -F a=b",
            "api /x -fa=b",
            "api /x --field a=b",
            "api /x --raw-field a=b",
            "foo",
            "--config x",
        ] {
            refused("gh", w);
        }
        for w in ["pr view 5", "run view 9", "auth status", "api /repos/a/b", "api -X GET /x", "api --method get /x", "issue list", "repo view a/b", "workflow list"] {
            assert_eq!(class("gh", w), Class::Plain, "{w}");
        }
    }

    #[test]
    fn gh_pr_issue_and_label_writes_go_through_the_outbox_not_the_proxy() {
        for w in [
            "pr merge 1",
            "pr create --title x",
            "pr comment 1 -b x",
            "pr close 1",
            "pr review 1 --approve",
            "pr edit 1 --title x",
            "pr ready 1",
            "pr checkout 1",
            "issue create --title x",
            "issue comment 1 -b x",
            "issue close 1",
            "issue edit 1",
            "label create x",
            "label delete x",
            "label edit x",
            "api graphql -f query=mutation",
            "api repos/x/y/issues --method POST",
            "api repos/x/y/issues --method=POST",
            "api repos/x/y/issues -XPOST",
            "api repos/x/y/issues -X POST",
            "api repos/x/y/issues -X=DELETE",
        ] {
            refused("gh", w);
        }
        for w in ["pr view 1 --json title", "pr list", "pr diff 1", "pr checks 1", "pr status", "issue view 1", "issue list", "issue status", "search prs foo", "api graphql"] {
            assert_eq!(class("gh", w), Class::Plain, "{w}");
        }
    }

    #[test]
    fn the_commands_the_issue_asks_for_still_run() {
        assert!(vet("ssh", &a("host uptime")).is_ok());
        assert!(vet("ssh", &a("-p 2222 -l root -o BatchMode=yes -o ConnectTimeout=5 -o StrictHostKeyChecking=accept-new host ls -la /tmp")).is_ok());
        let v = vet("ssh", &a("host ls -la /tmp")).unwrap();
        assert_eq!(v.args, vec!["host".to_string(), "ls -la /tmp".to_string()]);
        assert_eq!(class("docker", "ps"), Class::Plain);
        assert_eq!(class("kubectl", "get pods -n x"), Class::Plain);
    }
}
