#[cfg(unix)]
use agentbench_core::nodes::{Frame, decode};
use agentbench_core::nodes::{MAX_FRAME, Wire, encode};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const ENV_SOCK: &str = "AGENTBENCH_PROXY_SOCK";
pub const ENV_BIN: &str = "AGENTBENCH_PROXY_BIN";

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Reply {
    pub exit: i32,
    pub err: String,
    pub out: Vec<u8>,
}

pub fn socket_for(agents: &Path) -> PathBuf {
    agents.parent().unwrap_or(agents).join("proxy.sock")
}

fn local_path(arg: &str) -> &str {
    match arg.strip_prefix("--") {
        Some(rest) => rest.split_once('=').map_or(arg, |(_, v)| v),
        None => arg,
    }
}

#[cfg(unix)]
pub fn supported() -> bool {
    true
}

#[cfg(not(unix))]
pub fn supported() -> bool {
    false
}

pub fn unsupported_error() -> String {
    "the command proxy is not available on this platform".into()
}

pub fn node_path_refusal(name: &str, args: &[String], cwd: &Path, root: &Path) -> Option<String> {
    let cwd_real = cwd.canonicalize().ok();
    for arg in args {
        let value = local_path(arg);
        if value.is_empty() {
            continue;
        }
        let pathlike = value.contains('/') || value.starts_with('.');
        let full = if Path::new(value).is_absolute() { PathBuf::from(value) } else { cwd.join(value) };
        let Ok(real) = full.canonicalize() else { continue };
        if !pathlike && !real.is_file() {
            continue;
        }
        let on_node = (!root.as_os_str().is_empty() && real.starts_with(root)) || cwd_real.as_ref().is_some_and(|c| real.starts_with(c));
        if on_node {
            return Some(format!(
                "refused: {name} runs on the primary, which does not have {value} (it exists only on this node). Bring the content through a tool call instead: read the file with read_file and pass it as an argument or on stdin, or write results with write_file. Say in your reply that you hit this proxy limit."
            ));
        }
    }
    None
}

#[cfg(unix)]
async fn write_frame<W: AsyncWriteExt + Unpin>(w: &mut W, head: &Wire, tail: &[u8]) -> std::io::Result<()> {
    let body = encode(head, tail);
    w.write_all(&(body.len() as u32).to_be_bytes()).await?;
    w.write_all(&body).await?;
    w.flush().await
}

#[cfg(unix)]
async fn read_frame<R: AsyncReadExt + Unpin>(r: &mut R) -> Result<Frame, String> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await.map_err(|e| e.to_string())?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err("a proxy frame that is too large".into());
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await.map_err(|e| e.to_string())?;
    decode(&body)
}

pub fn two_way_refusal(name: &str, args: &[String]) -> Option<String> {
    if name != "ssh" {
        return None;
    }
    let words: Vec<&str> = args.iter().flat_map(|a| a.split_whitespace()).collect();
    let rsync = words.windows(2).any(|w| (w[0] == "rsync" || w[0].ends_with("/rsync")) && w[1] == "--server");
    let git = words.iter().any(|w| matches!(*w, "git-upload-pack" | "git-receive-pack" | "git-upload-archive"));
    let sftp = words.windows(2).any(|w| w == ["-s", "sftp"]) || (words.contains(&"-s") && words.last() == Some(&"sftp"));
    (rsync || git || sftp).then(|| {
        "refused: the node proxy sends all of stdin and then returns the output, so rsync, git and sftp over ssh cannot work through it. Copy files with a pipe instead, for example: tar cz DIR | ssh HOST 'tar xz -C DEST'".to_string()
    })
}

fn too_large(head: &Wire, stdin: usize) -> Option<String> {
    let used = encode(head, &[]).len();
    (stdin > MAX_FRAME - used).then(|| format!("stdin is over the {} bytes one proxy call can carry (the node link's {MAX_FRAME} byte frame), so nothing was run; send it in parts", MAX_FRAME - used))
}

pub async fn ask(sock: &Path, session: &str, name: &str, args: Vec<String>, cwd: &str, stdin: Vec<u8>) -> Result<Reply, String> {
    let head = Wire::Proxy { id: u64::MAX, session: session.to_string(), name: name.to_string(), args, cwd: cwd.to_string() };
    if let Some(why) = too_large(&head, stdin.len()) {
        return Err(why);
    }
    #[cfg(not(unix))]
    {
        let _ = (sock, head, stdin);
        Err(unsupported_error())
    }
    #[cfg(unix)]
    {
        let mut stream = tokio::net::UnixStream::connect(sock)
            .await
            .map_err(|e| format!("the node proxy is not running at {}: {e}", sock.display()))?;
        write_frame(&mut stream, &head, &stdin).await.map_err(|e| e.to_string())?;
        let frame = read_frame(&mut stream).await?;
        match frame.head {
            Wire::ProxyDone { exit, err, .. } => Ok(Reply { exit, err, out: frame.tail }),
            _ => Err("the node proxy answered with something else".into()),
        }
    }
}

#[cfg(unix)]
pub(crate) async fn listen(path: PathBuf, node: std::sync::Arc<crate::remote::Node>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path)?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let node = node.clone();
            tokio::spawn(async move {
                let Ok(frame) = read_frame(&mut stream).await else { return };
                let Wire::Proxy { session, name, args, cwd, .. } = frame.head else { return };
                let reply = node.forward_proxy(session, name, args, cwd, frame.tail).await;
                let _ = write_frame(&mut stream, &Wire::ProxyDone { id: 0, exit: reply.exit, err: reply.err }, &reply.out).await;
            });
        }
    });
    Ok(())
}

#[cfg(not(unix))]
pub(crate) async fn listen(path: PathBuf, node: std::sync::Arc<crate::remote::Node>) -> std::io::Result<()> {
    let _ = (path, node);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_in_the_worktree_is_refused_and_one_elsewhere_is_not() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        std::fs::write(root_path.join("a.yaml"), "x").unwrap();
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let why = node_path_refusal("kubectl", &args(&["apply", "-f", "./a.yaml"]), &root_path, &root_path).unwrap();
        assert!(why.contains("a.yaml") && why.contains("only on this node"), "{why}");
        assert!(node_path_refusal("kubectl", &args(&["apply", "--filename=a.yaml"]), &root_path, &root_path).is_some(), "a bare file name counts");
        std::fs::create_dir(root_path.join("build")).unwrap();
        assert!(node_path_refusal("docker", &args(&["build"]), &root_path, &root_path).is_none(), "a word that names a folder is not a file argument");
        assert!(node_path_refusal("kubectl", &args(&["apply", "--filename=./a.yaml"]), &root_path, &root_path).is_some());
        assert!(node_path_refusal("ssh", &args(&["host", "cat", "/etc/hostname"]), &root_path, &root_path).is_none());
        assert!(node_path_refusal("gh", &args(&["api", "repos/a/b"]), &root_path, &root_path).is_none());
        assert!(node_path_refusal("gh", &args(&["pr", "view"]), &root_path, Path::new("")).is_none());
        assert!(node_path_refusal("kubectl", &args(&["apply", "-f", "./a.yaml"]), &root_path, Path::new("")).is_some(), "the working directory counts as node only when no root is known");
    }

    #[tokio::test]
    async fn stdin_too_large_for_the_link_is_an_error_and_is_never_cut() {
        let why = ask(Path::new("/nowhere/missing.sock"), "s", "ssh", vec!["mac".into()], ".", vec![0; MAX_FRAME]).await.unwrap_err();
        assert!(why.contains("nothing was run"), "{why}");
    }

    #[test]
    fn two_way_protocols_over_ssh_are_refused_and_plain_commands_are_not() {
        let refused = |name: &str, a: &[&str]| two_way_refusal(name, &a.iter().map(|s| s.to_string()).collect::<Vec<_>>()).is_some();
        assert!(refused("ssh", &["mac", "rsync", "--server", "-vlogDtpre.iLsfxCIvu", ".", "git/x/"]));
        assert!(refused("ssh", &["-l", "u", "mac", "/usr/bin/rsync --server --sender . x"]));
        assert!(refused("ssh", &["git@host", "git-upload-pack 'a/b.git'"]));
        assert!(refused("ssh", &["git@host", "git-receive-pack 'a/b.git'"]));
        assert!(refused("ssh", &["-oBatchMode=yes", "-s", "--", "host", "sftp"]));
        assert!(!refused("ssh", &["mac", "wc -c"]));
        assert!(!refused("ssh", &["mac", "rsync --version"]));
        assert!(!refused("gh", &["rsync", "--server"]));
    }

    #[tokio::test]
    async fn an_ask_off_the_socket_reports_the_platform_error_on_any_platform() {
        let reply = ask(Path::new("/nowhere/missing.sock"), "s", "kubectl", vec!["get".into()], ".", Vec::new()).await;
        if supported() {
            assert!(reply.is_err() && !reply.unwrap_err().is_empty());
        } else {
            assert_eq!(reply.unwrap_err(), unsupported_error());
        }
    }
}
