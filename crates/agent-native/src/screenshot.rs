//! A picture of a web page, taken with a headless browser the machine already has.
//!
//! The picture goes back to the model the way `read_file` shows an image, so an agent can look at
//! the UI it just built. No browser is bundled: Chrome, Chromium or Edge is found on the path.

use super::media::{self, Media};
use agent_core::grants::Access;
use agent_core::workspace::Workspace;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;
const SIZE_MAX: u32 = 4000;
/// How long the page may run its scripts before the picture is taken.
const SETTLE: u64 = 2000;
const SETTLE_MAX: u64 = 20_000;

const BROWSERS: [&str; 7] = [
    "google-chrome",
    "google-chrome-stable",
    "chromium",
    "chromium-browser",
    "chrome",
    "microsoft-edge",
    "microsoft-edge-stable",
];

#[cfg(target_os = "macos")]
const APPS: [&str; 3] = [
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];
#[cfg(not(target_os = "macos"))]
const APPS: [&str; 0] = [];

const SINGLETON_TAIL: &str = "/org.chromium.Chromium.XXXXXX/SingletonSocket";

fn socket_room() -> usize {
    #[cfg(unix)]
    {
        let zero: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        let field = zero.sun_path.as_ptr() as usize;
        let whole = (&zero as *const libc::sockaddr_un) as usize;
        std::mem::size_of::<libc::sockaddr_un>() - (field - whole)
    }
    #[cfg(not(unix))]
    {
        usize::MAX
    }
}

fn fits(dir: &std::path::Path, room: usize) -> bool {
    dir.as_os_str().len() + SINGLETON_TAIL.len() < room
}

fn bases() -> Vec<PathBuf> {
    let mut v = vec![std::env::temp_dir()];
    if let Some(r) = std::env::var_os("XDG_RUNTIME_DIR") {
        v.push(PathBuf::from(r));
    }
    #[cfg(unix)]
    v.push(PathBuf::from("/tmp"));
    v
}

pub(super) fn temp_dir_in(prefix: &str, bases: &[PathBuf]) -> std::io::Result<tempfile::TempDir> {
    let room = socket_room();
    let mut last = None;
    for base in bases {
        if !base.is_dir() {
            continue;
        }
        match tempfile::Builder::new().prefix(prefix).tempdir_in(base) {
            Ok(dir) => {
                if fits(dir.path(), room) {
                    return Ok(dir);
                }
                last = Some(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("{} is too long for the browser socket path", dir.path().display()),
                ));
            }
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no usable temp directory for the browser")
    }))
}

pub(super) fn temp_dir(prefix: &str) -> std::io::Result<tempfile::TempDir> {
    temp_dir_in(prefix, &bases())
}

pub(super) fn browser() -> Option<PathBuf> {
    BROWSERS
        .iter()
        .map(std::path::Path::new)
        .find_map(super::resolve)
        .or_else(|| APPS.iter().map(PathBuf::from).find(|p| p.is_file()))
}

/// The address to open: web addresses as they are, a file by its absolute path.
pub(super) fn address(ws: &Workspace, target: &str, env: &[(String, String)]) -> Result<String, String> {
    let target = target.trim();
    if let Some((scheme, _)) = target.split_once("://") {
        return match scheme.to_ascii_lowercase().as_str() {
            "http" | "https" | "file" => Ok(target.to_string()),
            other => Err(format!(
                "{other}:// addresses are not supported, use http, https or a file path"
            )),
        };
    }
    if target.starts_with("localhost") || target.starts_with("127.0.0.1") {
        return Ok(format!("http://{target}"));
    }
    let target = &crate::files::expand(target, env)?;
    let file = ws.resolve_for(target, Access::Read)?;
    if !file.is_file() {
        return Err(format!("{} is not a file", ws.shown(&file)));
    }
    let abs = dunce::canonicalize(&file).map_err(|e| format!("{target}: {e}"))?;
    Ok(url::Url::from_file_path(&abs)
        .map_or_else(|_| format!("file://{}", abs.display()), String::from))
}

fn size(args: &Value, key: &str, default: u32) -> u32 {
    args.get(key).and_then(Value::as_u64).map_or(default, |n| (n as u32).clamp(100, SIZE_MAX))
}

/// Take the picture. Answers the image as media for the model, and keeps a copy at `save_to`
/// when asked.
pub async fn take(
    ws: &Workspace,
    args: &Value,
    env: &[(String, String)],
    stop: &tokio_util::sync::CancellationToken,
) -> Result<Media, String> {
    let target = args
        .get("url")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .ok_or("missing `url`")?;
    let url = address(ws, target, env)?;
    let browser = browser()
        .ok_or("screenshot needs Chrome, Chromium or Edge, and none was found on the path")?;
    let (w, h) = (size(args, "width", WIDTH), size(args, "height", HEIGHT));
    let settle = args.get("wait_ms").and_then(Value::as_u64).unwrap_or(SETTLE).min(SETTLE_MAX);
    let dir = temp_dir("agentbench-shot-").map_err(|e| format!("temp directory: {e}"))?;
    let least = Duration::from_millis(settle);
    let result = tokio::select! {
        r = super::browser::photograph(&browser, dir.path(), &url, (w, h), least) => r,
        _ = stop.cancelled() => Err("stopped".into()),
    };
    let media = result.and_then(|(bytes, loaded)| {
        let out = temp_dir("agentbench-png-").map_err(|e| format!("temp directory: {e}"))?;
        let png = out.path().join("shot.png");
        std::fs::write(&png, bytes).map_err(|e| format!("{}: {e}", png.display()))?;
        let still = if loaded { "" } else { " (the page was still loading)" };
        let shown = format!("screenshot of {target}{still}");
        if let Some(save) = args.get("save_to").and_then(Value::as_str) {
            let save = &crate::files::expand(save, env)?;
            let dest = ws.resolve_for(save, Access::Write)?;
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::copy(&png, &dest).map_err(|e| format!("{save}: {e}"))?;
        }
        let mut m = media::attachment(&png, "screenshot.png")?;
        m.note =
            format!("{shown} at {w}x{h}: {}", m.note.split_once(": ").map_or(&*m.note, |x| x.1));
        Ok(m)
    });
    drop(dir);
    media
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_web_pages_or_files() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        let e: &[(String, String)] = &[];
        std::fs::write(dir.path().join("a.html"), "x").unwrap();
        assert_eq!(address(&ws, "https://example.com/x", e).unwrap(), "https://example.com/x");
        assert_eq!(address(&ws, "localhost:3000", e).unwrap(), "http://localhost:3000");
        assert!(address(&ws, "ftp://example.com", e).is_err());
        let file = address(&ws, "a.html", e).unwrap();
        assert!(file.starts_with("file://") && file.ends_with("/a.html"), "{file}");
        assert!(address(&ws, "missing.html", e).is_err());
    }

    #[tokio::test]
    async fn a_page_is_photographed_when_a_browser_is_installed() {
        if browser().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.html"),
            "<body style='background:#246'><h1>hello</h1></body>",
        )
        .unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        let stop = tokio_util::sync::CancellationToken::new();
        let args = serde_json::json!({"url": "a.html", "width": 400, "height": 300});
        let m = take(&ws, &args, &[], &stop).await.unwrap();
        assert!(m.note.contains("screenshot of a.html"), "{}", m.note);
        assert_eq!(m.parts.iter().filter(|p| p["type"] == "image_url").count(), 1);
    }

    #[tokio::test]
    async fn a_page_with_a_request_that_never_ends_is_photographed() {
        if browser().is_none() {
            return;
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut head = [0u8; 2048];
                let n = std::io::Read::read(&mut stream, &mut head).unwrap_or(0);
                if head[..n].starts_with(b"GET / ") {
                    let body = "<body><h1>live</h1><img src='/never'><script>fetch('/never2')</script></body>";
                    let _ = std::io::Write::write_all(
                        &mut stream,
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    );
                } else {
                    held.push(stream);
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::open(dir.path()).unwrap();
        let stop = tokio_util::sync::CancellationToken::new();
        let args = serde_json::json!({"url": url, "width": 390, "height": 844, "save_to": "live.png"});
        let m = take(&ws, &args, &[], &stop).await.unwrap();
        assert!(m.note.contains("still loading"), "{}", m.note);
        let png = std::fs::read(dir.path().join("live.png")).unwrap();
        let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((side(16), side(20)), (390, 844));
    }

    #[test]
    fn a_long_tmpdir_is_skipped_for_a_short_one() {
        let root = tempfile::tempdir().unwrap();
        let long = root.path().join("x".repeat(80));
        std::fs::create_dir_all(&long).unwrap();
        #[cfg(unix)]
        let short = tempfile::Builder::new().prefix("ab-").tempdir_in("/tmp").unwrap();
        #[cfg(not(unix))]
        let short = tempfile::tempdir().unwrap();
        let short_path = short.path().to_path_buf();
        if !fits(&short_path, socket_room()) {
            return;
        }
        let kept = temp_dir_in("agentbench-shot-", &[long.clone(), short_path.clone()]).unwrap();
        assert!(kept.path().starts_with(&short_path), "{}", kept.path().display());
        assert!(fits(kept.path(), socket_room()));
        assert!(temp_dir_in("agentbench-shot-", &[long]).is_err());
        let gone = kept.path().to_path_buf();
        drop(kept);
        assert!(!gone.exists());
    }
}
