use agentbench::stall::{self, Phase};
use std::time::{Duration, Instant};

mod common;
use common::*;

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn a_blocked_frame_is_recorded_with_the_phase_it_blocked_in() {
    let _s = serial();
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [800.0, 600.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    stall::reset();
    stall::arm_with(Duration::from_millis(40), "set by the test");
    for phase in [Phase::Layout, Phase::Replies, Phase::SpeechFile, Phase::IconFile, Phase::ClipboardWrite, Phase::VoiceClipWrite] {
        let before = stall::records().len();
        h.state_mut().block_ui_in_for_test(phase, Duration::from_millis(400));
        h.step();
        let start = Instant::now();
        while !stall::records().iter().skip(before).any(|r| r.phase == phase.name()) && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let all = stall::records();
        let last = all
            .iter()
            .skip(before)
            .find(|r| r.phase == phase.name())
            .unwrap_or_else(|| panic!("no record for {phase:?}: {:?}", all.iter().skip(before).map(|r| r.line()).collect::<Vec<_>>()));
        assert!(last.elapsed_ms >= 40, "{}", last.line());
        assert_eq!(last.limit_source, "set by the test");
        assert!(last.pressure.contains("cpu psi"), "{}", last.line());
        h.state_mut().stop_blocking_ui_for_test();
        h.step();
    }
}

#[test]
fn a_quick_frame_leaves_no_record() {
    let _s = serial();
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), [800.0, 600.0]);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    stall::reset();
    stall::arm_with(Duration::from_millis(2000), "set by the test");
    h.run_steps(5);
    std::thread::sleep(Duration::from_millis(300));
    assert!(stall::records().is_empty(), "{:?}", stall::records().first().map(|r| r.line()));
}

#[test]
fn every_blocking_phase_is_named_and_distinct() {
    let mut names: Vec<_> = Phase::ALL.iter().map(|p| p.name()).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), Phase::ALL.len());
}

#[test]
fn every_file_or_system_call_in_the_frame_path_sits_under_a_phase() {
    let src = include_str!("../src/app.rs");
    let bar = include_str!("../src/app/bar.rs");
    let system = include_str!("../src/system.rs");
    for (file, text, needles) in [
        ("app.rs", src, ["Phase::Replies", "Phase::SpeechFile", "Phase::VoiceClipWrite"].as_slice()),
        ("system.rs", system, ["Phase::ClipboardWrite"].as_slice()),
        ("bar.rs", bar, ["spawn_blocking"].as_slice()),
    ] {
        for n in needles {
            assert!(text.contains(n), "{file} lost {n}");
        }
    }
    let used: Vec<&str> = Phase::ALL.iter().map(|p| match p {
        Phase::AfterUi | Phase::Layout | Phase::IconFile => "",
        Phase::Replies => "Phase::Replies",
        Phase::SpeechFile => "Phase::SpeechFile",
        Phase::ClipboardWrite => "Phase::ClipboardWrite",
        Phase::VoiceClipWrite => "Phase::VoiceClipWrite",
    }).collect();
    let all = format!("{src}{system}");
    for u in used.iter().filter(|u| !u.is_empty()) {
        assert!(all.contains(u), "{u} is never set");
    }
}
