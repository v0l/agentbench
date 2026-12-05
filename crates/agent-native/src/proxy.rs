#[cfg(unix)]
use agentbench_core::nodes::{Frame, Wire, decode, encode};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const STDIN_CAP: usize = 1024 * 1024;
pub const ENV_SOCK: &str = "AGENTBENCH_PROXY_SOCK";
pub const ENV_BIN: &str = "AGENTBENCH_PROXY_BIN";
#[cfg(unix)]
const FRAME_CAP: usize = 64 * 1024 * 1024;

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
    if len > FRAME_CAP {
        return Err("a proxy frame that is too large".into());
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await.map_err(|e| e.to_string())?;
    decode(&body)
}

pub async fn ask(sock: &Path, session: &str, name: &str, args: Vec<String>, cwd: &str, mut stdin: Vec<u8>) -> Result<Reply, String> {
    stdin.truncate(STDIN_CAP);
    #[cfg(not(unix))]
    {
        let _ = (sock, session, name, args, cwd);
        Err(unsupported_error())
    }
    #[cfg(unix)]
    {
        let mut stream = tokio::net::UnixStream::connect(sock)
            .await
            .map_err(|e| format!("the node proxy is not running at {}: {e}", sock.display()))?;
        let head = Wire::Proxy { id: 0, session: session.to_string(), name: name.to_string(), args, cwd: cwd.to_string() };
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
    async fn an_ask_off_the_socket_reports_the_platform_error_on_any_platform() {
        let reply = ask(Path::new("/nowhere/missing.sock"), "s", "kubectl", vec!["get".into()], ".", Vec::new()).await;
        if supported() {
            assert!(reply.is_err() && !reply.unwrap_err().is_empty());
        } else {
            assert_eq!(reply.unwrap_err(), unsupported_error());
        }
    }
}
