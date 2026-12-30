use agent_ui::viewer::Media;
use eframe::egui_wgpu::RenderState;
use egui::{Rect, Ui, UiBuilder, Vec2};
use egui_bench::prelude::*;
use lumina_video::{VideoControls, VideoControlsConfig, VideoPlayer, VideoState};
use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

static DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

pub fn set_dir(dir: PathBuf) {
    let _ = std::fs::remove_dir_all(&dir);
    *DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

fn dir() -> PathBuf {
    DIR.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(std::env::temp_dir)
}

pub fn plays(name: &str, mime: &str) -> bool {
    let kind = |mime: &str| matches!(agentbench_core::media_kind(mime), Some("audio" | "video"));
    kind(mime) || agentbench_core::mime_for(name).is_some_and(kind)
}

pub struct Clip {
    path: tempfile::TempPath,
    name: String,
}

impl Clip {
    pub fn write(name: &str, bytes: &[u8]) -> std::io::Result<Clip> {
        let dir = dir();
        std::fs::create_dir_all(&dir)?;
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()))
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let mut file = tempfile::Builder::new().prefix("agentbench-media-").suffix(&ext).tempfile_in(dir)?;
        file.write_all(bytes)?;
        Ok(Clip { path: file.into_temp_path(), name: name.to_string() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Playback {
    pub playing: bool,
    pub ended: bool,
    pub muted: bool,
    pub silent: bool,
    pub volume: u32,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub picture: Option<[u32; 2]>,
    pub codec: String,
    pub decoder: Option<String>,
    pub error: Option<String>,
    pub controls: Option<Rect>,
}

pub struct Player {
    player: VideoPlayer,
    clip: Clip,
    playback: Rc<RefCell<Playback>>,
    told: bool,
    told_silent: bool,
}

impl Player {
    pub fn open(clip: Clip, gpu: Option<&RenderState>) -> (Player, Rc<RefCell<Playback>>) {
        let url = clip.path().to_string_lossy().into_owned();
        let player = match gpu {
            Some(gpu) => VideoPlayer::with_wgpu(url, gpu),
            None => VideoPlayer::new(url),
        }
        .with_autoplay(true)
        .with_controls(false);
        log::info!("media {}: opening {}", clip.name, clip.path().display());
        let playback = Rc::new(RefCell::new(Playback::default()));
        (Player { player, clip, playback: playback.clone(), told: false, told_silent: false }, playback)
    }

    fn aspect(&self) -> Option<f32> {
        let meta = self.player.metadata()?;
        (meta.width > 0 && meta.height > 0).then(|| meta.aspect_ratio())
    }

    fn report(&mut self, controls: Rect) {
        let meta = self.player.metadata();
        let now = Playback {
            playing: self.player.is_playing(),
            ended: matches!(self.player.state(), VideoState::Ended),
            muted: self.player.is_muted(),
            silent: self.player.audio_handle().start_failed(),
            volume: self.player.volume(),
            position: self.player.position(),
            duration: self.player.duration(),
            picture: self.player.dimensions().filter(|(w, h)| *w > 0 && *h > 0).map(|(w, h)| [w, h]),
            codec: meta.map(|m| m.codec.clone()).unwrap_or_default(),
            decoder: self.player.decode_path().and_then(|p| p.decoder),
            error: match self.player.state() {
                VideoState::Error(e) => Some(e.to_string()),
                _ => None,
            },
            controls: Some(controls),
        };
        let name = &self.clip.name;
        if !self.told {
            if let Some(e) = &now.error {
                log::error!("media {name}: cannot play: {e}");
                self.told = true;
            } else if meta.is_some() && now.duration.is_some() {
                log::info!(
                    "media {name}: codec {} picture {:?} duration {:?} decoder {:?}",
                    now.codec,
                    now.picture,
                    now.duration,
                    now.decoder
                );
                self.told = true;
            }
        }
        if now.silent && !now.ended && !self.told_silent {
            log::warn!("media {name}: the sound output did not start");
            self.told_silent = true;
        }
        self.playback.replace(now);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        log::info!("media {}: closed at {:?}", self.clip.name, self.player.position());
    }
}

fn picture_in(room: Rect, aspect: Option<f32>) -> Rect {
    let Some(aspect) = aspect else { return room };
    let size = if room.width() / room.height() > aspect {
        Vec2::new(room.height() * aspect, room.height())
    } else {
        Vec2::new(room.width(), room.width() / aspect)
    };
    Rect::from_center_size(room.center(), size)
}

impl Media for Player {
    fn show(&mut self, ui: &mut Ui, room: Vec2) -> bool {
        let config = VideoControlsConfig {
            bar_color: CHASSIS,
            icon_color: READOUT,
            text_color: READOUT,
            progress_color: VALUE,
            ..Default::default()
        };
        let gap = ui.spacing().item_spacing.y;
        let volume_row = ui.spacing().interact_size.y + gap;
        let area = Vec2::new(room.x, (room.y - volume_row).max(config.bar_height * 2.0));
        let (area, _) = ui.allocate_exact_size(area, egui::Sense::hover());
        let (above, bar) = area.split_top_bottom_at_y(area.bottom() - config.bar_height);
        ui.painter().rect_filled(above, 0.0, egui::Color32::BLACK);
        let picture = picture_in(above, self.aspect());
        let mut child = ui.new_child(UiBuilder::new().max_rect(picture));
        self.player.show(&mut child, picture.size());

        let pressed = VideoControls::new(self.player.state(), self.player.position(), self.player.duration())
            .with_config(config)
            .with_muted(self.player.is_muted())
            .show(ui, area);
        if pressed.toggle_playback {
            self.player.toggle_playback();
        }
        if let Some(to) = pressed.seek_to {
            self.player.seek(to);
        }
        if pressed.toggle_mute {
            self.player.toggle_mute();
        }
        let mut volume = self.player.volume();
        ui.horizontal(|ui| {
            if ui.add(egui::Slider::new(&mut volume, 0..=100).text("volume").suffix("%")).changed() {
                self.player.set_volume(volume);
            }
            if self.told_silent {
                note(ui, "no sound output", WARN);
            }
        });
        self.report(bar);
        pressed.toggle_fullscreen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_and_video_play_and_other_files_do_not() {
        assert!(plays("a.mp4", "video/mp4"));
        assert!(plays("a", "audio/ogg"));
        assert!(plays("take.MKV", "application/octet-stream"));
        assert!(!plays("a.png", "image/png"));
        assert!(!plays("a.txt", "text/plain"));
    }

    #[test]
    fn a_clip_keeps_its_kind_hides_its_name_and_goes_with_the_player() {
        let clip = Clip::write("../we ird#%20.mp4", b"abc").unwrap();
        let path = clip.path().to_path_buf();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        assert_eq!(path.extension().unwrap(), "mp4");
        assert!(!path.to_string_lossy().contains('#'));
        drop(clip);
        assert!(!path.exists());
    }

    #[test]
    fn a_picture_keeps_its_shape_inside_any_room() {
        for room in [Vec2::new(1200.0, 520.0), Vec2::new(342.0, 500.0), Vec2::new(800.0, 80.0)] {
            for aspect in [16.0 / 9.0, 9.0 / 16.0, 1.0, 21.0 / 9.0] {
                let room = Rect::from_min_size(egui::pos2(10.0, 20.0), room);
                let got = picture_in(room, Some(aspect));
                assert!(room.expand(0.01).contains_rect(got), "{room:?} {got:?}");
                assert!((got.width() / got.height() - aspect).abs() < 0.01);
            }
        }
    }
}
