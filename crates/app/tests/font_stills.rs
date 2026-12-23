mod common;
use common::*;

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn header_pixels(img: &image::RgbaImage, rows: u32) -> Vec<u8> {
    image::imageops::crop_imm(img, 0, 0, img.width(), rows.min(img.height())).to_image().into_raw()
}

fn first_and_settled(size: [f32; 2], name: &str) {
    let rig = rig();
    agentbench::app::hold_font_scan_for_test();
    let mut h = harness_unsettled(vec![("url".into(), rig.url.clone())], Cfg { size, ..Cfg::default() });
    let begun = std::time::Instant::now();
    let mut held = 0u32;
    while h.state().overview().is_none() {
        assert!(begun.elapsed() < wait_ceiling(), "no overview");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    run_settled(&mut h, 3);
    assert_eq!(h.state().header_bottoms()[0], 0.0, "the header painted before the fonts arrived");
    assert!(!h.state().fonts_settled(), "the fonts arrived while held");
    agentbench::app::release_font_scan_for_test();
    while h.state().header_bottoms()[0] == 0.0 {
        assert!(begun.elapsed() < wait_ceiling(), "no header");
        h.step();
        held += 1;
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    h.step();
    let first = h.render().expect("rendered");
    println!("HOLD {name} steps {held} ms {} frames60 {:.1}", begun.elapsed().as_millis(), begun.elapsed().as_secs_f32() * 60.0);
    while !h.state().fonts_settled() {
        h.step();
    }
    h.run_steps(5);
    let settled = h.render().expect("rendered");
    let [top, last] = h.state().header_bottoms();
    assert_eq!(top, last, "the header moved between the first painted frame and the settled one");
    let rows = top.ceil() as u32;
    let diff = header_pixels(&first, rows)
        .iter()
        .zip(header_pixels(&settled, rows))
        .filter(|(a, b)| *a != b)
        .count();
    println!("DIFF {name} header rows {rows} differing bytes {diff}");
    let dir = std::env::var("STILLS_DIR").unwrap_or_default();
    if !dir.is_empty() {
        first.save(format!("{dir}/{name}-first.png")).unwrap();
        settled.save(format!("{dir}/{name}-settled.png")).unwrap();
    }
    assert_eq!(diff, 0, "the header pixels changed after the swap");
}

#[test]
fn a_held_font_scan_stays_held_past_a_slow_overview() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let rig = rig();
    agentbench::app::hold_font_scan_for_test();
    let mut h = harness_unsettled(vec![("url".into(), rig.url.clone())], Cfg::default());
    let begun = std::time::Instant::now();
    while begun.elapsed() < std::time::Duration::from_millis(900) {
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!h.state().fonts_settled(), "the fonts arrived while the scan was held");
    assert_eq!(h.state().header_bottoms()[0], 0.0, "the header painted before the fonts arrived");
    agentbench::app::release_font_scan_for_test();
}

#[test]
fn the_first_painted_header_equals_the_settled_one_on_desktop_and_phone() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    first_and_settled([1280.0, 800.0], "desktop-1280x800");
    first_and_settled([390.0, 844.0], "phone-390x844");
}
