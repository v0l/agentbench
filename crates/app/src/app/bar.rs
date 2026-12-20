use super::*;
use base64::Engine;

const ICON_BYTES: u64 = 256 * 1024;

pub(super) fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let mut out: String = match words.as_slice() {
        [] => "?".to_string(),
        [one] => one.chars().take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    out = out.to_uppercase();
    out
}

pub(super) fn colour_of(name: &str) -> egui::Color32 {
    let hue = name.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
    egui::Color32::from(egui::ecolor::Hsva::new(hue as f32 / 360.0, 0.45, 0.55, 1.0))
}

pub(super) const ICON_HINT: &str = "Optional. Path to a small image: PNG, JPEG, WebP, GIF, BMP or ICO. SVG is not supported.";

const SVG_UNSUPPORTED: &str = "SVG is not supported: use PNG, JPEG, WebP, GIF, BMP or ICO";

fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_lowercase();
    head.contains("<svg")
}

static PICKED: std::sync::Mutex<Vec<(u32, String)>> = std::sync::Mutex::new(Vec::new());

pub(super) fn take_picked_icon(slot: u32) -> Option<String> {
    let mut got = PICKED.lock().ok()?;
    let at = got.iter().position(|(s, _)| *s == slot)?;
    Some(got.remove(at).1)
}

pub(super) fn pick_icon_button(ui: &mut Ui, slot: u32) {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    if ui.add(Key::new("choose icon file").outline(VALUE)).clicked() {
        let ctx = ui.ctx().clone();
        crate::spawn(async move {
            let Some(file) = rfd::AsyncFileDialog::new()
                .set_title("Workspace icon")
                .add_filter("images", &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico"])
                .pick_file()
                .await
            else {
                return;
            };
            if let Ok(mut got) = PICKED.lock() {
                got.push((slot, file.path().to_string_lossy().to_string()));
            }
            ctx.request_repaint();
        });
    }
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    let _ = (ui, slot);
}

pub(super) fn icon_path(text: &str) -> std::path::PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from);
    icon_path_in(text, home)
}

fn icon_path_in(text: &str, home: Option<std::path::PathBuf>) -> std::path::PathBuf {
    let mut t = text.trim();
    loop {
        let unquoted = t.trim_matches(|c| c == '"' || c == '\'').trim();
        if unquoted == t {
            break;
        }
        t = unquoted;
    }
    let t = t.strip_prefix("file://").unwrap_or(t);
    for prefix in ["~/", "~\\", "$HOME/", "${HOME}/"] {
        if let (Some(rest), Some(h)) = (t.strip_prefix(prefix), &home) {
            return h.join(rest);
        }
    }
    if t == "~"
        && let Some(h) = home
    {
        return h;
    }
    std::path::PathBuf::from(t)
}

pub(super) fn icon_from_file(path: &str) -> Result<String, String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        Err("icon files cannot be read here".to_string())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let p = icon_path(path);
        let meta = std::fs::metadata(&p).map_err(|_| "file not found".to_string())?;
        if !meta.is_file() {
            return Err("not a file".to_string());
        }
        if meta.len() > ICON_BYTES {
            return Err(format!("over {} KB: resize it", ICON_BYTES / 1024));
        }
        let bytes = std::fs::read(&p).map_err(|_| "file could not be read".to_string())?;
        if crate::attach::decode(&bytes).is_none() {
            return Err(if looks_like_svg(&bytes) { SVG_UNSUPPORTED } else { "not an image" }.to_string());
        }
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
    }
}

type IconChecks = std::collections::HashMap<String, Option<Option<String>>>;

static ICON_CHECKS: std::sync::Mutex<Option<IconChecks>> = std::sync::Mutex::new(None);

pub(super) fn icon_problem(ctx: &egui::Context, icon: &str) -> Option<String> {
    let t = icon.trim();
    if t.is_empty() || t.len() > 2048 || decode_icon(t).is_some() {
        return None;
    }
    let mut guard = ICON_CHECKS.lock().unwrap_or_else(|e| e.into_inner());
    let checks = guard.get_or_insert_with(Default::default);
    if checks.len() > 64 {
        checks.clear();
    }
    match checks.get(t) {
        Some(Some(done)) => return done.clone(),
        Some(None) => return None,
        None => {}
    }
    checks.insert(t.to_string(), None);
    let (key, ctx) = (t.to_string(), ctx.clone());
    crate::spawn_blocking(move || {
        let result = icon_from_file(&key).err();
        ICON_CHECKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(key, Some(result));
        ctx.request_repaint();
    });
    None
}

pub(super) fn keep_icon(icon: &mut String) -> Option<String> {
    if icon.trim().is_empty() {
        icon.clear();
        return None;
    }
    if decode_icon(icon).is_some() {
        return None;
    }
    match icon_from_file(icon) {
        Ok(encoded) => {
            *icon = encoded;
            None
        }
        Err(e) => Some(e),
    }
}

fn decode_icon(icon: &str) -> Option<egui::ColorImage> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(icon.trim()).ok()?;
    crate::attach::decode(&bytes)
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod icon_tests {
    use super::*;

    fn png_bytes() -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn home_with(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("icon-home-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), bytes).unwrap();
        dir
    }

    #[test]
    fn tilde_expands_to_home() {
        let home = home_with("logo.png", &png_bytes());
        let got = icon_path_in("~/logo.png", Some(home.clone()));
        assert_eq!(got, home.join("logo.png"));
        assert!(icon_from_file(got.to_str().unwrap()).is_ok());
    }

    #[test]
    fn quotes_file_urls_and_home_vars_are_stripped() {
        let home = std::path::PathBuf::from("/h");
        let want = home.join("a b.png");
        for text in ["\"~/a b.png\"", "  '~/a b.png' ", "$HOME/a b.png", "${HOME}/a b.png", "~\\a b.png"] {
            assert_eq!(icon_path_in(text, Some(home.clone())), want, "{text}");
        }
        assert_eq!(icon_path_in("file:///x/y.png", Some(home)), std::path::PathBuf::from("/x/y.png"));
    }

    #[test]
    fn unreadable_icon_keeps_the_text_and_says_why() {
        let mut icon = "/definitely/missing.png".to_string();
        assert_eq!(keep_icon(&mut icon).as_deref(), Some("file not found"));
        assert_eq!(icon, "/definitely/missing.png");

        let home = home_with("notes.txt", b"hello");
        let path = home.join("notes.txt").to_string_lossy().to_string();
        assert_eq!(icon_from_file(&path), Err("not an image".to_string()));

        let big = home_with("big.png", &vec![0u8; ICON_BYTES as usize + 1]);
        let path = big.join("big.png").to_string_lossy().to_string();
        assert!(icon_from_file(&path).unwrap_err().contains("256 KB"));
    }

    #[test]
    fn a_saved_icon_is_encoded_and_survives_a_second_save() {
        let home = home_with("ok.png", &png_bytes());
        let mut icon = home.join("ok.png").to_string_lossy().to_string();
        assert_eq!(keep_icon(&mut icon), None);
        assert!(decode_icon(&icon).is_some());
        let first = icon.clone();
        assert_eq!(keep_icon(&mut icon), None);
        assert_eq!(icon, first);
    }

    #[test]
    fn empty_icon_stays_empty() {
        let mut icon = "  ".to_string();
        assert_eq!(keep_icon(&mut icon), None);
        assert!(icon.is_empty());
    }
}

impl App {
    fn workspace_texture(&mut self, ctx: &egui::Context, slot: u32) -> Option<egui::TextureHandle> {
        let icon = self.servers.iter().find(|r| r.slot == slot).map(|r| r.icon.clone()).unwrap_or_default();
        if icon.is_empty() {
            self.server_icons.remove(&slot);
            return None;
        }
        if self.server_icons.get(&slot).is_none_or(|(have, _)| *have != icon) {
            let tex = decode_icon(&icon)
                .map(|img| ctx.load_texture(format!("workspace-icon-{slot}"), img, Default::default()));
            self.server_icons.insert(slot, (icon, tex));
        }
        self.server_icons.get(&slot).and_then(|(_, t)| t.clone())
    }

    pub fn workspace_bar_shown(&self) -> bool {
        !self.servers.is_empty() && self.client.is_some()
    }

    pub(super) fn workspace_bar(&mut self, ui: &mut Ui) {
        if !self.workspace_bar_shown() {
            return;
        }
        let ctx = ui.ctx().clone();
        let icon = if agent_ui::key::phone(&ctx) { agent_ui::key::TAP } else { 40.0 };
        let mut pick: Option<Option<u32>> = None;
        let mut add = false;
        let entries: Vec<(Option<u32>, String)> = std::iter::once((None, "all workspaces".to_string()))
            .chain(self.server_names().into_iter().map(|(s, n)| (Some(s), n)))
            .collect();
        egui::Panel::left("workspaces")
            .exact_size(56.0)
            .resizable(false)
            .frame(egui::Frame::NONE.fill(CHASSIS.gamma_multiply(0.6)).inner_margin(egui::Margin::symmetric(8, 8)))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for (slot, name) in &entries {
                    let tex = slot.and_then(|s| self.workspace_texture(&ctx, s));
                    let selected = self.view == *slot;
                    let (running, waiting, pending, down) = match slot {
                        Some(s) => {
                            let (r, w, p) = self.client.as_ref().map_or((0, 0, 0), |c| c.activity(*s));
                            (r, w, p, self.client.as_ref().is_some_and(|c| c.offline(*s).is_some()))
                        }
                        None => {
                            let c = self.client.as_ref();
                            let all = c.map(|c| c.slots()).unwrap_or_default();
                            let sum = |f: fn((usize, usize, usize)) -> usize| {
                                all.iter().map(|s| f(c.map_or((0, 0, 0), |c| c.activity(*s)))).sum::<usize>()
                            };
                            (sum(|a| a.0), sum(|a| a.1), sum(|a| a.2), false)
                        }
                    };
                    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(icon), Sense::click());
                    let label = match slot {
                        Some(_) => format!("workspace {name}"),
                        None => "all workspaces".to_string(),
                    };
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
                    let fill = match slot {
                        Some(_) => colour_of(name),
                        None => CHASSIS.gamma_multiply(1.6),
                    };
                    let fade = if down { 0.35 } else { 1.0 };
                    let radius = if selected || resp.hovered() { 12.0 } else { 20.0 };
                    ui.painter().rect_filled(rect, radius, fill.gamma_multiply(fade));
                    if let Some(tex) = &tex {
                        egui::Image::new((tex.id(), rect.size()))
                            .corner_radius(radius)
                            .tint(egui::Color32::WHITE.gamma_multiply(fade))
                            .paint_at(ui, rect);
                    } else {
                        let text = if slot.is_some() { initials(name) } else { "ALL".to_string() };
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            text,
                            egui::FontId::proportional(14.0),
                            egui::Color32::WHITE.gamma_multiply(fade),
                        );
                    }
                    if selected {
                        let pill = egui::Rect::from_min_size(
                            egui::pos2(ui.max_rect().left() - 8.0, rect.center().y - 10.0),
                            Vec2::new(3.0, 20.0),
                        );
                        ui.painter().rect_filled(pill, 1.5, VALUE);
                    }
                    if !down && waiting + pending > 0 {
                        ui.painter().circle_filled(rect.right_top() + Vec2::new(-3.0, 3.0), 6.0, CHASSIS);
                        ui.painter().circle_filled(rect.right_top() + Vec2::new(-3.0, 3.0), 4.5, FAULT);
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::Button,
                                true,
                                format!("{label}, needs you"),
                            )
                        });
                    } else if down {
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label}, offline"))
                        });
                    } else if running > 0 {
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{label}, working"))
                        });
                        ui.painter().circle_filled(rect.right_bottom() + Vec2::new(-3.0, -3.0), 6.0, CHASSIS);
                        ui.painter().circle_filled(rect.right_bottom() + Vec2::new(-3.0, -3.0), 4.5, TRACE);
                    }
                    let tip = self.workspace_tip(*slot, name, down);
                    resp.clone().on_hover_ui(|ui| {
                        for (i, line) in tip.iter().enumerate() {
                            ui.label(egui::RichText::new(line).size(if i == 0 { 12.0 } else { 10.5 }));
                        }
                    });
                    if resp.clicked() {
                        pick = Some(*slot);
                    }
                    if slot.is_none() {
                        ui.separator();
                    }
                }
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(icon), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "add workspace"));
                ui.painter().rect_stroke(rect, 20.0, Stroke::new(1.0, LEGEND), egui::StrokeKind::Inside);
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "+",
                    egui::FontId::proportional(20.0),
                    LEGEND,
                );
                resp.clone().on_hover_text("Add a workspace: another agentbench server");
                add = resp.clicked();
            });
        if let Some(view) = pick {
            self.set_view(view);
        }
        if add {
            let slot = self.servers.iter().map(|r| r.slot).max().unwrap_or(0) + 1;
            self.add_workspace = Some(Remote {
                slot,
                name: String::new(),
                url: String::new(),
                token: String::new(),
                icon: String::new(),
                pin: String::new(),
            });
        }
    }

    pub fn workspace_tip(&self, slot: Option<u32>, name: &str, down: bool) -> Vec<String> {
        let Some(c) = &self.client else {
            return vec![name.to_string()];
        };
        let Some(slot) = slot else {
            return vec!["All workspaces".to_string(), "projects and chats from every workspace together".to_string()];
        };
        let mut out = vec![name.to_string(), c.url(slot)];
        out.push(agentbench_core::pin::trust_of(&c.url(slot), &c.pin(slot)).label().to_string());
        if let Some(e) = c.offline(slot).filter(|_| down)
            && let Some((pinned, got)) = agentbench_core::pin::mismatch(e)
        {
            out.push(format!("the certificate changed: pinned {pinned}, server presented {got}"));
        }
        out.extend(c.compat(slot).notice());
        match (down, c.host(slot)) {
            (true, _) => out.push("server offline".to_string()),
            (false, Some(h)) => out.push(format!(
                "RAM {}%, disk {}%, CPU {}%",
                h.mem_percent(),
                h.disk_percent(),
                h.cpu_percent()
            )),
            (false, None) => {}
        }
        out
    }

    pub(super) fn add_workspace_modal(&mut self, ctx: &egui::Context) {
        let Some(mut w) = self.add_workspace.take() else {
            return;
        };
        let (mut go, mut close) = (false, false);
        let mut check = false;
        let mut accept: Option<String> = None;
        if let Some(trust::Trust::Checking(rx)) = &self.add_trust
            && let Ok(done) = rx.try_recv()
        {
            match done {
                Ok(None) => {
                    self.add_trust = None;
                    go = true;
                }
                Ok(Some(info)) => self.add_trust = Some(trust::Trust::Ask(info)),
                Err(e) => self.add_trust = Some(trust::Trust::Failed(e)),
            }
        }
        let m = egui::Modal::new(egui::Id::unique("add-workspace"))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(modal_width(ctx, 500.0));
                modal_title(ui, "Add a workspace");
                section(ui, "workspace", "another agentbench server", |ui| {
                    row(ui, "name", |ui| {
                        field(ui, &mut w.name, "workstation");
                    });
                    row_help(ui, "address", "Where that server listens, or the link `agentbench-server connect` prints there.", |ui| {
                        if field(ui, &mut w.url, "https://agentbench.example.com").changed() {
                            w.take_link();
                        }
                    });
                    row_help(ui, "token", "Printed by `agentbench-server connect` on that machine.", |ui| {
                        secret(ui, &mut w.token);
                    });
                    let state = agentbench_core::pin::trust_of(&w.url, &w.pin);
                    if !w.url.trim().is_empty() && !w.url.trim().starts_with("agentbench://") && !matches!(self.add_trust, Some(trust::Trust::Ask(_))) {
                        note(ui, state.label(), if state.warns() { FAULT } else { LEGEND });
                    }
                    match &self.add_trust {
                        Some(trust::Trust::Checking(_)) => note(ui, "reading the certificate", LEGEND),
                        Some(trust::Trust::Ask(info)) => {
                            note(ui, "This server uses a certificate that is not signed by a known authority. Check the fingerprint against `agentbench-server tls fingerprint` on that machine, then trust it.", LEGEND);
                            for line in trust::lines(info) {
                                note(ui, line, VALUE);
                            }
                        }
                        Some(trust::Trust::Failed(e)) => note(ui, format!("could not reach the server: {e}"), FAULT),
                        None => {}
                    }
                    row_help(ui, "icon", ICON_HINT, |ui| {
                        if let Some(p) = take_picked_icon(w.slot) {
                            w.icon = p;
                        }
                        field(ui, &mut w.icon, "/path/to/icon.png");
                    });
                    pick_icon_button(ui, w.slot);                    if let Some(e) = icon_problem(ui.ctx(), &w.icon) {
                        note(ui, e, FAULT);
                    }
                });
                if w.url.trim().is_empty() || w.token.trim().is_empty() {
                    note(ui, "Add is off: a server address and token needed. Paste a pairing link to fill both.", FAULT);
                }
                footer(ui, |ui| {
                    let ready = !w.url.trim().is_empty() && !w.token.trim().is_empty();
                    if let Some(trust::Trust::Ask(info)) = &self.add_trust {
                        if ui.add(Key::new("trust certificate").solid(READOUT).min_width(100.0)).clicked() {
                            accept = Some(info.fingerprint.clone());
                        }
                    } else if ui.add(Key::new("add").solid(READOUT).enabled(ready).min_width(100.0)).clicked() {
                        if trust::needs_check(&w.url, &w.pin) {
                            check = true;
                        } else {
                            go = true;
                        }
                    }
                    if ui.add(Key::new("cancel").outline(VALUE).min_width(100.0)).clicked() {
                        close = true;
                    }
                });
            });
        if m.should_close() {
            close = true;
        }
        if check {
            let ctx2 = ctx.clone();
            self.add_trust = Some(trust::Trust::Checking(trust::probe(w.url.trim(), move || ctx2.request_repaint())));
        }
        if let Some(fp) = accept {
            w.pin = fp;
            self.add_trust = None;
            go = true;
        }
        if close {
            self.add_trust = None;
        }
        if go && keep_icon(&mut w.icon).is_some() {
            go = false;
        }
        if go {
            let name = if w.name.trim().is_empty() { crate::hub::host_name(&w.url) } else { w.name.trim().to_string() };
            let slot = self.add_server(&name, w.url.trim(), w.token.trim());
            if let Some(r) = self.servers.iter_mut().find(|r| r.slot == slot) {
                r.icon = w.icon.clone();
                r.pin = w.pin.trim().to_string();
            }
            self.sync_servers();
            self.set_view(Some(slot));
        } else if !close {
            self.add_workspace = Some(w);
        }
    }
}
