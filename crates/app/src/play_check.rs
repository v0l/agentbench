use crate::media::{Clip, Playback, Player};
use agent_ui::viewer::Media;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub struct Options {
    pub file: PathBuf,
    pub seconds: u64,
    pub size: [f32; 2],
    pub still: Option<PathBuf>,
    pub json: bool,
}

struct Window {
    bytes: Vec<u8>,
    name: String,
    open: Option<(Player, Rc<RefCell<Playback>>)>,
    failed: Option<String>,
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.open.is_none() && self.failed.is_none() {
            match Clip::write(&self.name, &self.bytes) {
                Ok(clip) => self.open = Some(Player::open(clip, frame.wgpu_render_state())),
                Err(e) => self.failed = Some(e.to_string()),
            }
        }
        if let Some((player, _)) = &mut self.open {
            let room = ui.available_size();
            player.show(ui, room);
        }
    }
}

type H = Harness<'static, Window>;

fn now(h: &H) -> Playback {
    h.state().open.as_ref().map(|(_, p)| p.borrow().clone()).unwrap_or_default()
}

fn until(h: &mut H, wait: Duration, done: impl Fn(&Playback) -> bool) -> bool {
    let end = Instant::now() + wait;
    while Instant::now() < end {
        h.step();
        let p = now(h);
        if done(&p) {
            return true;
        }
        if p.error.is_some() || h.state().failed.is_some() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn click(h: &mut H, at: egui::Pos2) {
    h.hover_at(at);
    h.step();
    h.drag_at(at);
    h.step();
    h.drop_at(at);
    h.step();
}

pub fn run(options: Options) -> Result<u8, String> {
    let bytes = std::fs::read(&options.file).map_err(|e| format!("{}: {e}", options.file.display()))?;
    let name = options.file.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut setup = egui_kittest::wgpu::default_wgpu_setup();
    lumina_video::request_video_features(&mut setup);
    let mut h: H = Harness::builder().with_size(options.size).wgpu_setup(setup).build_eframe(move |cc| {
        egui_bench::theme::install(&cc.egui_ctx);
        Window { bytes, name, open: None, failed: None }
    });
    let wait = Duration::from_secs(20);
    let mut steps: Vec<(&str, bool)> = Vec::new();
    let length = Duration::from_secs(options.seconds);
    steps.push(("play", until(&mut h, wait + length, |p| p.position >= length || p.ended)));
    let played = now(&h);
    if let Some(path) = &options.still {
        let image = h.render()?;
        image.save(path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    if let (true, Some(bar)) = (steps[0].1, played.controls) {
        if !played.ended {
            click(&mut h, bar.left_center() + egui::vec2(20.0, 0.0));
            steps.push(("pause", until(&mut h, wait, |p| !p.playing)));
        }
        if let Some(total) = played.duration {
            click(&mut h, bar.center());
            let near = total.mul_f32(0.15)..total.mul_f32(0.85);
            steps.push(("seek", until(&mut h, wait, |p| near.contains(&p.position))));
        }
        h.get_by_role(egui::accesskit::Role::Slider).focus();
        h.step();
        h.key_press(egui::Key::ArrowLeft);
        steps.push(("volume", until(&mut h, wait, |p| p.volume != played.volume)));
    }
    let last = now(&h);
    let error = last.error.clone().or_else(|| h.state().failed.clone());
    let passed = error.is_none() && steps.iter().all(|(_, ok)| *ok);
    if options.json {
        println!(
            "{}",
            serde_json::json!({
                "codec": played.codec,
                "picture": played.picture,
                "duration_ms": played.duration.map(|d| d.as_millis() as u64),
                "decoder": played.decoder,
                "played_to_ms": played.position.as_millis() as u64,
                "position_ms": last.position.as_millis() as u64,
                "volume": last.volume,
                "silent": last.silent,
                "steps": steps.iter().map(|(name, ok)| serde_json::json!({"step": name, "ok": ok})).collect::<Vec<_>>(),
                "error": error,
                "passed": passed,
            })
        );
    } else {
        println!("codec: {}", played.codec);
        println!("picture: {}", played.picture.map_or("none".into(), |[w, h]| format!("{w} x {h}")));
        println!("duration: {:?}", played.duration);
        println!("decoder: {}", played.decoder.as_deref().unwrap_or("not reported"));
        println!("played to: {:?}", played.position);
        for (step, ok) in &steps {
            println!("{step}: {}", if *ok { "ok" } else { "failed" });
        }
        println!("ended at: {:?}, volume {}%", last.position, last.volume);
        println!("sound output: {}", if last.silent { "did not start" } else { "ok" });
        if let Some(e) = &error {
            println!("error: {e}");
        }
    }
    Ok(if passed { 0 } else { 1 })
}
