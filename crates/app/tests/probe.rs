use agentbench::App;
use agentbench::probe;
use egui_kittest::Harness;
use std::time::{Duration, Instant};

mod common;
use common::*;

fn drag(h: &mut Harness<'_, App>, size: [f32; 2], seconds: u64) {
    let end = Instant::now() + Duration::from_secs(seconds);
    let mut y = 0.0f32;
    let mut up = true;
    let mut tessellate_ms = 0.0f64;
    let mut shapes = 0usize;
    let mut vertices = 0usize;
    let mut frames = 0usize;
    h.event(egui::Event::PointerMoved(egui::pos2(size[0] * 0.5, size[1] * 0.4)));
    while Instant::now() < end {
        y += 60.0;
        if y > 3000.0 {
            y = 0.0;
            up = !up;
        }
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            source: egui::MouseWheelSource::Unknown,
            delta: egui::vec2(0.0, if up { 60.0 } else { -60.0 }),
            modifiers: egui::Modifiers::NONE,
            phase: egui::TouchPhase::Move,
        });
        h.step();
        let t = Instant::now();
        let shape_list = h.output().shapes.clone();
        let prims = h.ctx.tessellate(shape_list.clone(), h.ctx.pixels_per_point());
        tessellate_ms += t.elapsed().as_secs_f64() * 1000.0;
        shapes += shape_list.len();
        vertices += prims
            .iter()
            .map(|p| match &p.primitive {
                egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                _ => 0,
            })
            .sum::<usize>();
        frames += 1;
    }
    println!(
        "PROBE tessellate {:.2} ms/frame, {} shapes/frame, {} vertices/frame over {frames} frames",
        tessellate_ms / frames as f64,
        shapes / frames,
        vertices / frames
    );
}

fn open_long(size: [f32; 2], turns: usize) -> (Rig, Harness<'static, App>) {
    let rig = rig();
    let s = long_chat(&rig, turns);
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(s.id, s.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(s.id) >= (turns * 5).min(150));
    h.run_steps(6);
    (rig, h)
}

#[test]
#[ignore]
fn probe_dragging_a_long_chat() {
    let size = match std::env::var("PROBE_SIZE").as_deref() {
        Ok("desktop") => [1280.0, 800.0],
        _ => [412.0, 900.0],
    };
    probe::enable(true);
    let (_rig, mut h) = open_long(size, 120);
    probe::reset();
    drag(&mut h, size, 10);
    let r = probe::last().expect("a probe window");
    println!("{}", r.line());
}

#[test]
#[ignore]
fn serve_a_long_chat_for_the_emulator() {
    let rig = rig();
    let s = long_chat(&rig, 120);
    let port = rig.url.rsplit(':').next().unwrap().to_string();
    std::fs::write("/tmp/probe-port", &port).unwrap();
    println!("PROBE serving session {} on port {port}", s.id);
    std::thread::sleep(Duration::from_secs(
        std::env::var("SERVE_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(1800),
    ));
}

#[test]
fn an_idle_chat_does_not_keep_repainting() {
    probe::enable(true);
    let (_rig, mut h) = open_long([412.0, 900.0], 20);
    probe::reset();
    let start = Instant::now();
    for _ in 0..40 {
        h.step();
        std::thread::sleep(Duration::from_millis(25));
    }
    let seconds = start.elapsed().as_secs_f64();
    let per_second = probe::repaints_so_far() as f64 / seconds;
    println!("PROBE idle repaints/s {per_second:.1}");
    assert!(
        per_second <= IDLE_REPAINTS_PER_SECOND,
        "idle chat requested {per_second:.1} repaints/s"
    );
}

const IDLE_REPAINTS_PER_SECOND: f64 = 5.0;
