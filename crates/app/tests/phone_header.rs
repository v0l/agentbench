use agentbench::App;
use egui_kittest::Harness;

mod common;
use common::*;

const DESKTOP_HEADER: f32 = 121.0;
const TITLE: &str = "Worker retries the failed tool call after the provider drops the stream mid reply";

fn quota(model: &str, now: i64) -> agentbench_core::Quota {
    agentbench_core::Quota {
        model: model.into(),
        window: "7d".into(),
        used_pct: 18.0,
        resets_at: now + (5 * 1440 + 20 * 60) * 60_000,
        updated_at: now,
        ..Default::default()
    }
}

fn open_busy_session(size: [f32; 2]) -> (Rig, Harness<'static, App>, agentbench_core::SessionId) {
    let rig = rig();
    let session =
        rig.store.sessions().unwrap().into_iter().find(|s| s.title == "say hello").unwrap();
    rig.store.set_title(session.id, TITLE, true).unwrap();
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_session(session.id, session.project_id);
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) == 3);
    let now = agentbench_core::now_ms();
    let mut o = h.state().overview().unwrap().clone();
    o.usage = Some(agentbench_core::UsageReport {
        spend: agentbench_core::Spend { today_usd: 256.46, total_usd: 300.0, projects: vec![] },
        quotas: vec![quota("code-high", now), quota("code-x-high", now)],
    });
    h.state_mut().inject_reply(agentbench::client::Reply::Overview(o));
    h.run_steps(6);
    (rig, h, session.id)
}

fn ink_bands(img: &image::RgbaImage, top: u32, bottom: u32) -> Vec<(u32, u32)> {
    let blank = |y: u32| {
        let bg = img.get_pixel(1, y);
        (0..img.width()).all(|x| img.get_pixel(x, y) == bg)
    };
    let mut bands = Vec::new();
    let mut start = None;
    for y in top..bottom.min(img.height()) {
        match (blank(y), start) {
            (false, None) => start = Some(y),
            (true, Some(s)) => {
                bands.push((s, y));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        bands.push((s, bottom));
    }
    bands
}

fn measure(size: [f32; 2], name: &str) -> (f32, Vec<(u32, u32)>) {
    agentbench::app::fail_font_scan_for_test();
    let (_rig, mut h, sid) = open_busy_session(size);
    shot(&mut h, name);
    let top = h.state().transcript_view_top(sid);
    let img = h.render().expect("rendered");
    let bands = ink_bands(&img, 0, top.floor() as u32);
    println!("HEADER {name} {size:?} transcript starts at {top:.0} ({:.1}% of {}) bands {bands:?}", top / size[1] * 100.0, size[1]);
    (top, bands)
}

#[test]
fn the_phone_header_has_no_empty_row_and_the_transcript_starts_high() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let (top, bands) = measure(size, &format!("header-phone-{}", size[0] as u32));
        let mut edge = 0u32;
        for (from, to) in &bands {
            assert!(from - edge <= 20, "an empty row of {}px above y {from} at {size:?}: {bands:?}", from - edge);
            edge = *to;
        }
        assert!(top <= size[1] * 0.2, "the header takes {top}px of {}px", size[1]);
    }
}

#[test]
fn the_desktop_header_is_measured() {
    let (top, _) = measure([1280.0, 800.0], "header-desktop-1280");
    assert_eq!(top, DESKTOP_HEADER, "the desktop header is {top}px");
}
