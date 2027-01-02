//! Files sent with a message: picked, dropped or pasted into the composer, then shown in the
//! transcript. Reading, encoding and decoding all happen off the UI thread.

use agentbench_core::{Attachment, SessionId, Upload};
use base64::Engine;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};

/// A file waiting in the composer.
pub struct Pending {
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub data: std::sync::Arc<Vec<u8>>,
    pub preview: Option<egui::TextureHandle>,
}

impl Pending {
    pub fn upload(&self) -> Upload {
        Upload {
            name: self.name.clone(),
            mime: self.mime.clone(),
            data: base64::engine::general_purpose::STANDARD.encode(self.data.as_slice()),
        }
    }

    pub fn is_image(&self) -> bool {
        agentbench_core::media_kind(&self.mime) == Some("image")
    }
}

/// A file read in the background, on its way to the composer.
pub enum Arrived {
    File { session: Option<SessionId>, name: String, mime: String, data: Vec<u8>, preview: Option<egui::ColorImage> },
    Failed { owner: Option<SessionId>, name: String, why: String },
    Saved(String),
    CopiedText { name: String, text: String },
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    SavedTo { key: (SessionId, agentbench_core::Id), path: std::path::PathBuf, told: String },
}

pub use agent_ui::transcript::{Thumb, excerpt};

pub struct Tray {
    pub files: HashMap<SessionId, Vec<Pending>>,
    pub pending: HashMap<SessionId, Vec<String>>,
    pub fresh_files: Vec<Pending>,
    pub fresh_pending: usize,
    tx: Sender<Arrived>,
    rx: Receiver<Arrived>,
    thumbs: HashMap<(SessionId, agentbench_core::Id), Thumb>,
    thumb_tx: Sender<((SessionId, agentbench_core::Id), Option<egui::ColorImage>)>,
    thumb_rx: Receiver<((SessionId, agentbench_core::Id), Option<egui::ColorImage>)>,
    texts: HashMap<Key, Body>,
    saved: HashMap<Key, std::path::PathBuf>,
    text_tx: Sender<(Key, Option<String>)>,
    text_rx: Receiver<(Key, Option<String>)>,
}

type Key = (SessionId, agentbench_core::Id);

pub use agent_ui::transcript::Body;

impl Default for Tray {
    fn default() -> Self {
        let (tx, rx) = channel();
        let (thumb_tx, thumb_rx) = channel();
        let (text_tx, text_rx) = channel();
        Tray {
            files: HashMap::new(),
            pending: HashMap::new(),
            fresh_files: Vec::new(),
            fresh_pending: 0,
            tx,
            rx,
            thumbs: HashMap::new(),
            thumb_tx,
            thumb_rx,
            texts: HashMap::new(),
            saved: HashMap::new(),
            text_tx,
            text_rx,
        }
    }
}

/// Longest edge of a preview or thumbnail.
const THUMB_EDGE: u32 = 320;

impl Tray {
    pub fn saved_path(&self, key: Key) -> Option<std::path::PathBuf> {
        self.saved.get(&key).cloned()
    }

    pub fn sender(&self) -> Sender<Arrived> {
        self.tx.clone()
    }

    pub fn files_for(&mut self, session: SessionId) -> &mut Vec<Pending> {
        self.files.entry(session).or_default()
    }

    pub fn files_of(&self, session: SessionId) -> &[Pending] {
        self.files.get(&session).map_or(&[], Vec::as_slice)
    }

    pub fn take_for(&mut self, session: SessionId) -> Vec<Upload> {
        self.files_for(session).drain(..).map(|p| p.upload()).collect()
    }

    pub fn begin_download(&mut self, session: SessionId, name: &str) {
        self.pending.entry(session).or_default().push(name.to_string());
    }

    pub fn finish_download(&mut self, session: SessionId, name: &str) {
        if let Some(names) = self.pending.get_mut(&session)
            && let Some(at) = names.iter().position(|n| n == name)
        {
            names.remove(at);
        }
        self.pending.retain(|_, names| !names.is_empty());
    }

    pub fn pending_for(&self, session: SessionId) -> usize {
        self.pending.get(&session).map_or(0, Vec::len)
    }

    pub fn take_fresh(&mut self) -> Vec<Upload> {
        self.fresh_files.drain(..).map(|p| p.upload()).collect()
    }

    pub fn accept_unowned(&mut self, pending: Pending) {
        self.fresh_files.push(pending);
    }

    pub fn clear_fresh_pending(&mut self) {
        self.fresh_pending = 0;
    }

    pub fn fail_download(&mut self, session: SessionId, name: &str) {
        self.finish_download(session, name);
    }

    /// Take in whatever finished reading. A message for the user comes back when one failed.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<(bool, String)> {
        let mut problem = None;
        for got in self.rx.try_iter().collect::<Vec<_>>() {
            match got {
                Arrived::File { session, name, mime, data, preview } => {
                    if let Some(owner) = session {
                        self.finish_download(owner, &name);
                    } else if self.fresh_pending > 0 {
                        self.fresh_pending = self.fresh_pending.saturating_sub(1);
                    }
                    if self.files.values().map(Vec::len).sum::<usize>() + self.fresh_files.len() >= agentbench_core::ATTACHMENTS_MAX {
                        problem = Some((
                            false,
                            format!(
                                "at most {} files go with one message",
                                agentbench_core::ATTACHMENTS_MAX
                            ),
                        ));
                        continue;
                    }
                    let preview = preview.map(|img| {
                        ctx.load_texture(format!("pending-{name}"), img, Default::default())
                    });
                    if let Some(owner) = session {
                        self.files.entry(owner).or_default().push(Pending {
                            size: data.len(),
                            name,
                            mime,
                            data: std::sync::Arc::new(data),
                            preview,
                        });
                    } else {
                        self.accept_unowned(Pending {
                            size: data.len(),
                            name,
                            mime,
                            data: std::sync::Arc::new(data),
                            preview,
                        });
                    }
                }
                Arrived::Failed { owner, name, why } => {
                    match owner {
                        Some(s) => self.fail_download(s, &name),
                        None => self.clear_fresh_pending(),
                    }
                    problem = Some((false, why));
                }
                Arrived::Saved(e) => problem = Some((true, e)),
                Arrived::CopiedText { name, text } => {
                    problem = Some(match crate::system::write_clipboard_checked(&text) {
                        Ok(()) => {
                            ctx.copy_text(text);
                            (true, format!("Copied {name}"))
                        }
                        Err(e) => (false, format!("could not copy {name}: {e}")),
                    });
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
                Arrived::SavedTo { key, path, told } => {
                    self.saved.insert(key, path);
                    problem = Some((true, told));
                }
            }
        }
        for (key, img) in self.thumb_rx.try_iter().collect::<Vec<_>>() {
            let thumb = match img {
                Some(img) => Thumb::Ready(ctx.load_texture(
                    format!("attachment-{}-{}", key.0, key.1),
                    img,
                    Default::default(),
                )),
                None => Thumb::Failed,
            };
            self.thumbs.insert(key, thumb);
        }
        for (key, text) in self.text_rx.try_iter().collect::<Vec<_>>() {
            let body = match text {
                Some(t) => Body::Ready(t.into()),
                None => Body::Failed,
            };
            self.texts.insert(key, body);
        }
        problem
    }

    pub fn body(
        &mut self,
        session: SessionId,
        a: &Attachment,
        fetch: impl FnOnce(Sender<(Key, Option<String>)>),
    ) -> &Body {
        let tx = self.text_tx.clone();
        self.texts.entry((session, a.id)).or_insert_with(|| {
            fetch(tx);
            Body::Loading
        })
    }

    pub fn ready(&self) -> usize {
        self.thumbs.values().filter(|t| matches!(t, Thumb::Ready(_))).count()
    }



    /// The thumbnail of a transcript picture, starting its download the first time it is asked for.
    pub fn thumb(
        &mut self,
        session: SessionId,
        a: &Attachment,
        fetch: impl FnOnce(Sender<((SessionId, agentbench_core::Id), Option<egui::ColorImage>)>),
    ) -> &Thumb {
        let key = (session, a.id);
        let tx = self.thumb_tx.clone();
        self.thumbs.entry(key).or_insert_with(|| {
            fetch(tx);
            Thumb::Loading
        })
    }
}

/// Read a file the user dropped or picked, off the UI thread.
pub fn arrive(tx: Sender<Arrived>, ctx: egui::Context, name: String, data: Vec<u8>) {
    arrive_for(tx, ctx, None, name, data);
}

pub fn arrive_for(tx: Sender<Arrived>, ctx: egui::Context, session: Option<SessionId>, name: String, data: Vec<u8>) {
    crate::spawn_blocking(move || {
        let _ = tx.send(check_for(session, name, data));
        ctx.request_repaint();
    });
}

fn check_for(session: Option<SessionId>, name: String, data: Vec<u8>) -> Arrived {
    if data.len() > agentbench_core::ATTACHMENT_MAX {
        return Arrived::Failed {
            owner: session,
            name: name.clone(),
            why: format!("{name} is over {} MB", agentbench_core::ATTACHMENT_MAX >> 20),
        };
    }
    let mime = agentbench_core::mime_for(&name)
        .map(str::to_string)
        .or_else(|| sniff(&data))
        .unwrap_or_else(|| "application/octet-stream".into());
    let preview =
        (agentbench_core::media_kind(&mime) == Some("image")).then(|| decode(&data)).flatten();
    Arrived::File { session, name, mime, data, preview }
}

fn sniff(data: &[u8]) -> Option<String> {
    image::guess_format(data).ok().map(|f| f.to_mime_type().to_string())
}

/// A picture decoded and shrunk for the screen.
pub fn decode(data: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(data).ok()?;
    let img = if img.width() > THUMB_EDGE || img.height() > THUMB_EDGE {
        img.thumbnail(THUMB_EDGE, THUMB_EDGE)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
}

/// A picture on the clipboard, as a PNG, read off the UI thread.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn paste(tx: Sender<Arrived>, ctx: egui::Context) {
    paste_for(tx, ctx, None)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn paste_for(tx: Sender<Arrived>, ctx: egui::Context, session: Option<SessionId>) {
    crate::spawn_blocking(move || {
        let got = clipboard_png().map(|png| check_for(session, format!("pasted-{}.png", stamp()), png));
        if let Some(got) = got {
            let _ = tx.send(got);
            ctx.request_repaint();
        }
    });
}

#[cfg(target_os = "android")]
pub fn paste_for(tx: Sender<Arrived>, ctx: egui::Context, session: Option<SessionId>) {
    crate::spawn_blocking(move || {
        let got = crate::voice::android::clipboard_file();
        if let Some((name, data)) = got {
            let _ = tx.send(check_for(session, name, data));
            ctx.request_repaint();
        }
    });
}

#[cfg(target_arch = "wasm32")]
pub fn paste_for(_tx: Sender<Arrived>, _ctx: egui::Context, _session: Option<SessionId>) {}

#[cfg(any(target_arch = "wasm32", target_os = "android"))]
pub fn paste(_tx: Sender<Arrived>, _ctx: egui::Context) {}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn clipboard_png() -> Option<Vec<u8>> {
    let img = arboard::Clipboard::new().ok()?.get_image().ok()?;
    let rgba =
        image::RgbaImage::from_raw(img.width as u32, img.height as u32, img.bytes.into_owned())?;
    let mut out = std::io::Cursor::new(Vec::new());
    rgba.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn stamp() -> String {
    web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_default()
}

/// Let the user pick files with the system's dialog.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn pick(tx: Sender<Arrived>, ctx: egui::Context) {
    pick_for(tx, ctx, None)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn pick_for(tx: Sender<Arrived>, ctx: egui::Context, session: Option<SessionId>) {
    crate::spawn(async move {
        let Some(files) = rfd::AsyncFileDialog::new().set_title("Attach files").pick_files().await
        else {
            return;
        };
        for f in files {
            let name = f.file_name();
            let data = f.read().await;
            arrive_for(tx.clone(), ctx.clone(), session, name, data);
        }
    });
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn save_keyed(
    tx: Sender<Arrived>,
    ctx: egui::Context,
    key: (SessionId, agentbench_core::Id),
    name: String,
    _mime: String,
    data: Vec<u8>,
) {
    save_as(tx, ctx, key, name, data);
}

#[cfg(any(target_arch = "wasm32", target_os = "android"))]
pub fn save_keyed(
    tx: Sender<Arrived>,
    ctx: egui::Context,
    _key: (SessionId, agentbench_core::Id),
    name: String,
    mime: String,
    data: Vec<u8>,
) {
    save(tx, ctx, name, mime, data, false);
}

/// Hand a file to the system's default app: downloaded to the cache on a computer, to Downloads
/// and viewed on Android.
#[cfg(target_os = "android")]
pub fn open_external(
    client: &crate::hub::Hub,
    tx: Sender<Arrived>,
    ctx: egui::Context,
    session: SessionId,
    file: &Attachment,
) {
    let (name, mime) = (file.name.clone(), file.mime.clone());
    if is_runnable(&name) {
        let _ = tx.send(Arrived::Failed {
            owner: None,
            name: name.clone(),
            why: format!("could not open {name}: programs and scripts are not opened, save it instead"),
        });
        ctx.request_repaint();
        return;
    }
    client.attachment(session, file.id, move |bytes| match bytes {
        Some(data) => save(tx, ctx, name, mime, data, true),
        None => {
            let _ = tx.send(Arrived::Failed {
                owner: Some(session),
                name: name.clone(),
                why: format!("could not download {name}"),
            });
            ctx.request_repaint();
        }
    });
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub use open_attachment as open_external;

#[cfg(target_arch = "wasm32")]
pub fn open_external(
    _client: &crate::hub::Hub,
    tx: Sender<Arrived>,
    ctx: egui::Context,
    _session: SessionId,
    file: &Attachment,
) {
    let _ = tx.send(Arrived::Failed {
        owner: None,
        name: file.name.clone(),
        why: format!("{} cannot be opened from the browser app", file.name),
    });
    ctx.request_repaint();
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn save_as(
    tx: Sender<Arrived>,
    ctx: egui::Context,
    key: (SessionId, agentbench_core::Id),
    name: String,
    data: Vec<u8>,
) {
    crate::spawn(async move {
        let Some(target) = rfd::AsyncFileDialog::new().set_file_name(&name).save_file().await
        else {
            return;
        };
        let told = match target.write(&data).await {
            Ok(()) => Arrived::SavedTo {
                key,
                path: target.path().to_path_buf(),
                told: format!("saved {name}"),
            },
            Err(e) => Arrived::Failed {
                owner: None,
                name: name.clone(),
                why: format!("could not save {name}: {e}"),
            },
        };
        let _ = tx.send(told);
        ctx.request_repaint();
    });
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub type OpenFn = std::sync::Arc<dyn Fn(&std::path::Path) -> Result<(), String> + Send + Sync>;

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
static OPENER: std::sync::Mutex<Option<OpenFn>> = std::sync::Mutex::new(None);

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
static CACHE: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Replace what opens a file, so tests never start a real program.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn set_opener(f: OpenFn) {
    *OPENER.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn set_cache_dir(dir: std::path::PathBuf) {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn system_open(path: &std::path::Path) -> Result<(), String> {
    opener::open(path).map_err(|e| format!("no default app could open it ({e})"))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn current_opener() -> OpenFn {
    let set = OPENER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    set.unwrap_or_else(|| std::sync::Arc::new(system_open))
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
const CACHE_DAYS: u64 = 7;

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn default_cache() -> std::path::PathBuf {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    let base = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library").join("Caches"))
    } else {
        env("XDG_CACHE_HOME").or_else(|| env("HOME").map(|h| h.join(".cache")))
    };
    base.unwrap_or_else(std::env::temp_dir).join("agentbench").join("attachments")
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn cache_dir() -> std::path::PathBuf {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    let set = CACHE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let dir = set.unwrap_or_else(default_cache);
    let swept = dir.clone();
    SWEPT.call_once(move || sweep(&swept, CACHE_DAYS));
    dir
}

/// Remove downloaded files not touched for `days` days.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn sweep(dir: &std::path::Path, days: u64) {
    let limit = std::time::Duration::from_secs(days * 86400);
    let Ok(sessions) = std::fs::read_dir(dir) else { return };
    for entry in sessions.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > limit);
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A file name that stays inside its folder: no separators, no traversal, never empty.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last.chars().filter(|c| !c.is_control() && !"<>:\"|?*".contains(*c)).collect();
    let clean = clean.trim().trim_matches('.').trim().to_string();
    if clean.is_empty() { "file".to_string() } else { clean }
}

const RUNNABLE: &[&str] = &[
    "sh", "bash", "zsh", "fish", "csh", "ksh", "desktop", "exe", "bat", "cmd", "com", "scr", "msi",
    "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "lnk", "reg", "appimage", "jar", "run",
    "app", "command", "pkg", "dmg", "deb", "rpm", "apk", "py", "pl", "rb", "hta", "cpl", "url",
    "workflow", "action", "terminal",
];

/// Files that would run something, or install it, when handed to the system to open.
pub fn is_runnable(name: &str) -> bool {
    let name = name.to_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e.trim());
    ext.is_some_and(|e| RUNNABLE.contains(&e))
}

/// Where an attachment is kept after download.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn cached_path(dir: &std::path::Path, key: (SessionId, agentbench_core::Id), name: &str) -> std::path::PathBuf {
    dir.join(key.0.to_string()).join(key.1.to_string()).join(safe_name(name))
}

/// The downloaded copy, when it is there and the right size.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn already_downloaded(
    dir: &std::path::Path,
    key: (SessionId, agentbench_core::Id),
    name: &str,
    size: u64,
) -> Option<std::path::PathBuf> {
    let path = cached_path(dir, key, name);
    (std::fs::metadata(&path).ok()?.len() == size).then_some(path)
}

/// Write the bytes under the cache (unless already there) and open them. Never runs the file.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn open_bytes(
    dir: &std::path::Path,
    open: &dyn Fn(&std::path::Path) -> Result<(), String>,
    key: (SessionId, agentbench_core::Id),
    name: &str,
    data: &[u8],
) -> Result<std::path::PathBuf, String> {
    if is_runnable(name) {
        return Err("programs and scripts are not opened, save it instead".into());
    }
    let path = match already_downloaded(dir, key, name, data.len() as u64) {
        Some(p) => p,
        None => {
            let path = cached_path(dir, key, name);
            let parent = path.parent().ok_or("no folder")?;
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            std::fs::write(&path, data).map_err(|e| e.to_string())?;
            path
        }
    };
    open(&path)?;
    Ok(path)
}

/// Open a file with the system's default app, downloading it first when needed.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn open_attachment(
    client: &crate::hub::Hub,
    tx: Sender<Arrived>,
    ctx: egui::Context,
    session: SessionId,
    file: &Attachment,
) {
    let key = (session, file.id);
    let (name, size) = (file.name.clone(), file.size);
    let fail = {
        let (tx, ctx, name) = (tx.clone(), ctx.clone(), name.clone());
        move |why: String| {
            let _ = tx.send(Arrived::Failed {
                owner: None,
                name: name.clone(),
                why: format!("could not open {name}: {why}"),
            });
            ctx.request_repaint();
        }
    };
    if is_runnable(&name) {
        return fail("programs and scripts are not opened, save it instead".into());
    }
    let dir = cache_dir();
    if let Some(path) = already_downloaded(&dir, key, &name, size) {
        let open = current_opener();
        crate::spawn_blocking(move || {
            if let Err(e) = open(&path) {
                fail(e);
            }
        });
        return;
    }
    client.attachment(session, file.id, move |bytes| match bytes {
        None => fail("the download failed".into()),
        Some(data) => {
            let open = current_opener();
            crate::spawn_blocking(move || {
                if let Err(e) = open_bytes(&dir, &*open, key, &name, &data) {
                    fail(e);
                }
            });
        }
    });
}

/// Show the folder holding a saved file.
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn reveal(tx: Sender<Arrived>, ctx: egui::Context, path: std::path::PathBuf) {
    let open = current_opener();
    crate::spawn_blocking(move || {
        let folder = path.parent().map(|p| p.to_path_buf()).unwrap_or(path.clone());
        if let Err(e) = open(&folder) {
            let _ = tx.send(Arrived::Failed {
                owner: None,
                name: String::new(),
                why: format!("could not open the folder: {e}"),
            });
            ctx.request_repaint();
        }
    });
}

pub fn copy_image(tx: Sender<Arrived>, ctx: egui::Context, name: String, mime: String, data: Vec<u8>) {
    crate::spawn_blocking(move || {
        let told = match crate::system::write_clipboard_image(&name, &mime, &data) {
            Ok(()) => Arrived::Saved(format!("Copied {name}")),
            Err(e) => Arrived::Failed {
                owner: None,
                name: name.clone(),
                why: format!("could not copy {name}: {e}"),
            },
        };
        let _ = tx.send(told);
        ctx.request_repaint();
    });
}

#[cfg(target_os = "android")]
pub fn save(tx: Sender<Arrived>, ctx: egui::Context, name: String, mime: String, data: Vec<u8>, view: bool) {
    crate::spawn_blocking(move || {
        let told = match crate::voice::android::save_download(&name, &mime, &data, view) {
            Ok(()) => Arrived::Saved(format!("saved {name} to Downloads")),
            Err(e) => Arrived::Failed {
                owner: None,
                name: name.clone(),
                why: format!("could not save {name}: {e}"),
            },
        };
        let _ = tx.send(told);
        ctx.request_repaint();
    });
}

#[cfg(target_arch = "wasm32")]
pub fn save(tx: Sender<Arrived>, ctx: egui::Context, name: String, _mime: String, _data: Vec<u8>, _view: bool) {
    let _ = tx.send(Arrived::Failed {
        owner: None,
        name: name.clone(),
        why: format!("{name} cannot be saved from the browser app"),
    });
    ctx.request_repaint();
}

#[cfg(target_os = "android")]
pub fn pick(tx: Sender<Arrived>, ctx: egui::Context) {
    pick_for(tx, ctx, None)
}

#[cfg(target_os = "android")]
pub fn pick_for(tx: Sender<Arrived>, ctx: egui::Context, session: Option<SessionId>) {
    use crate::voice::android::{open_file_picker, picker_busy, take_picked};
    if let Err(e) = open_file_picker() {
        let _ = tx.send(Arrived::Failed {
            owner: session,
            name: String::new(),
            why: format!("could not open the file picker: {e}"),
        });
        ctx.request_repaint();
        return;
    }
    crate::spawn_blocking(move || {
        let give_up = web_time::Instant::now() + web_time::Duration::from_secs(600);
        loop {
            match take_picked() {
                Some(f) => match f.data {
                    Some(data) => arrive_for(tx.clone(), ctx.clone(), session, f.name, data),
                    None => {
                        let _ = tx.send(Arrived::Failed {
                            owner: session,
                            name: f.name.clone(),
                            why: format!("could not read {}", f.name),
                        });
                        ctx.request_repaint();
                    }
                },
                None if !picker_busy() || web_time::Instant::now() > give_up => break,
                None => std::thread::sleep(std::time::Duration::from_millis(150)),
            }
        }
    });
}

#[cfg(target_arch = "wasm32")]
pub fn pick(_tx: Sender<Arrived>, _ctx: egui::Context) {}

#[cfg(target_arch = "wasm32")]
pub fn pick_for(_tx: Sender<Arrived>, _ctx: egui::Context, _session: Option<SessionId>) {}

pub fn can_pick() -> bool {
    cfg!(not(target_arch = "wasm32"))
}

pub use agent_ui::widgets::size;

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_dropped_picture_gets_its_type_and_a_small_preview() {
        let Arrived::File { mime, preview, .. } = check_for(None, "shot.png".into(), png(1200, 600)) else {
            panic!("refused");
        };
        assert_eq!(mime, "image/png");
        let p = preview.expect("a preview");
        assert_eq!(p.size, [THUMB_EDGE as usize, THUMB_EDGE as usize / 2]);
    }

    #[test]
    fn a_nameless_picture_is_known_by_its_bytes() {
        let Arrived::File { mime, .. } = check_for(None, "clipboard".into(), png(4, 4)) else {
            panic!("refused");
        };
        assert_eq!(mime, "image/png");
    }

    #[test]
    fn an_excerpt_stops_at_forty_lines_and_counts_the_rest() {
        let text = (0..100).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        let (shown, more) = excerpt(&text);
        assert_eq!((shown.lines().count(), more), (40, 60));
        assert_eq!(excerpt("a\nb"), ("a\nb".to_string(), 0));
    }

    #[test]
    fn a_file_name_cannot_leave_its_folder() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("..\\..\\evil.txt"), "evil.txt");
        assert_eq!(safe_name("a/b/report.pdf"), "report.pdf");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(""), "file");
        assert_eq!(safe_name("re:port?.pdf"), "report.pdf");
    }

    #[test]
    fn programs_and_scripts_are_not_opened() {
        for n in ["a.sh", "x.EXE", "run.bat", "t.desktop", "App.AppImage", "x.jar", "m.msi", "p.ps1"] {
            assert!(is_runnable(n), "{n}");
        }
        for n in ["a.txt", "pic.png", "report.pdf", "notes", "sh", "archive.tar.gz"] {
            assert!(!is_runnable(n), "{n}");
        }
    }

    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    #[test]
    fn open_writes_the_file_once_and_hands_its_path_to_the_opener() {
        let dir = std::env::temp_dir().join(format!("ab-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sid = SessionId::default();
        let seen = std::sync::Mutex::new(Vec::new());
        let open = |p: &std::path::Path| {
            seen.lock().unwrap().push(p.to_path_buf());
            Ok(())
        };
        let path = open_bytes(&dir, &open, (sid, 9), "../r.txt", b"hello").unwrap();
        assert_eq!(path, dir.join(sid.to_string()).join("9").join("r.txt"));
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        std::fs::write(&path, b"HELLO").unwrap();
        open_bytes(&dir, &open, (sid, 9), "../r.txt", b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"HELLO", "same size file is reused");
        assert_eq!(*seen.lock().unwrap(), vec![path.clone(), path.clone()]);
        assert!(open_bytes(&dir, &open, (sid, 9), "x.sh", b"#!").is_err());
        assert_eq!(seen.lock().unwrap().len(), 2);
        let failing = |_: &std::path::Path| Err("no handler".to_string());
        assert_eq!(open_bytes(&dir, &failing, (sid, 9), "r.txt", b"hello").unwrap_err(), "no handler");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sid(n: u8) -> SessionId {
        format!("00000000-0000-0000-0000-{n:012}").parse().unwrap()
    }

    #[test]
    fn pending_for_a_session_counts_only_that_sessions_downloads() {
        let mut tray = Tray::default();
        tray.begin_download(sid(1), "a.txt");
        tray.begin_download(sid(1), "b.txt");
        tray.begin_download(sid(2), "c.txt");
        assert_eq!(tray.pending_for(sid(1)), 2);
        assert_eq!(tray.pending_for(sid(2)), 1);
        tray.finish_download(sid(1), "a.txt");
        assert_eq!(tray.pending_for(sid(1)), 1);
        assert_eq!(tray.pending_for(sid(99)), 0);
    }

    #[test]
    fn files_for_a_session_take_only_that_sessions_files() {
        let mut tray = Tray::default();
        tray.files_for(sid(1)).push(Pending { name: "one.txt".into(), mime: "text/plain".into(), size: 1, data: std::sync::Arc::new(vec![1]), preview: None });
        tray.files_for(sid(2)).push(Pending { name: "two.txt".into(), mime: "text/plain".into(), size: 1, data: std::sync::Arc::new(vec![2]), preview: None });
        let one = tray.take_for(sid(1));
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].name, "one.txt");
        assert_eq!(tray.files_for(sid(2)).len(), 1);
        assert_eq!(tray.pending_for(sid(1)), 0);
    }

    #[test]
    fn a_file_attached_to_a_new_chat_survives_after_a_chat_had_files() {
        let mut tray = Tray::default();
        tray.files_for(sid(1)).push(Pending { name: "old.txt".into(), mime: "text/plain".into(), size: 1, data: std::sync::Arc::new(vec![1]), preview: None });
        assert_eq!(tray.take_for(sid(1)).len(), 1);
        tray.accept_unowned(Pending { name: "new.txt".into(), mime: "text/plain".into(), size: 1, data: std::sync::Arc::new(vec![2]), preview: None });
        assert_eq!(tray.fresh_files.len(), 1);
        assert_eq!(tray.fresh_files[0].name, "new.txt");
    }

    #[test]
    fn a_failed_fresh_read_clears_fresh_pending() {
        let mut tray = Tray { fresh_pending: 1, ..Default::default() };
        tray.clear_fresh_pending();
        assert_eq!(tray.fresh_pending, 0);
    }

    #[test]
    fn a_failed_download_clears_the_sessions_pending_entry() {
        let mut tray = Tray::default();
        tray.begin_download(sid(1), "a.txt");
        tray.fail_download(sid(1), "a.txt");
        assert_eq!(tray.pending_for(sid(1)), 0);
    }

    #[test]
    fn a_file_too_big_is_refused() {
        let big = vec![0u8; agentbench_core::ATTACHMENT_MAX + 1];
        assert!(matches!(check_for(None, "a.bin".into(), big), Arrived::Failed { why, .. } if why.contains("MB")));
    }
}
