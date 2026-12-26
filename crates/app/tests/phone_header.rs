use agentbench::App;
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};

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
    until_quiet(&mut h, "the transcript", |h| h.state().transcript_len(session.id) >= 3);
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

const PARENT: &str = "Desktop surround passthrough bug in tvbench and every other place it was seen last week";
const BRANCH: &str = "issue-3715-chat-header-chips-wrap-into-a-one-word-column-on-the-child-of-chip";
const PROJECT: &str = "a-project-with-a-rather-long-name-that-goes-on-and-on";

fn open_child_session(size: [f32; 2], parent_is_supervisor: bool) -> (Rig, Harness<'static, App>) {
    let (rig, mut h, sid) = open_busy_session(size);
    let mut o = h.state().overview().unwrap().clone();
    let mut parent = o.sessions.iter().find(|s| s.id == sid).unwrap().clone();
    parent.id = serde_json::from_value(serde_json::json!("00000000-0000-4000-8000-000000000009")).unwrap();
    parent.parent = None;
    parent.title = PARENT.into();
    let child = o.sessions.iter_mut().find(|s| s.id == sid).unwrap();
    child.parent = Some(parent.id);
    child.status = agentbench_core::SessionStatus::Running;
    let (project_id, worktree_id) = (child.project_id, child.worktree_id);
    o.projects.iter_mut().find(|p| p.id == project_id).unwrap().name = PROJECT.into();
    let tree = o.worktrees.iter_mut().find(|w| w.id == worktree_id).unwrap();
    tree.branch = Some(BRANCH.into());
    tree.base = Some(format!("base-of-{BRANCH}"));
    tree.node_name = "a-worker-node-with-a-long-host-name".into();
    tree.main = false;
    if parent_is_supervisor {
        o.supervisor = Some(parent.id);
    }
    o.sessions.push(parent);
    h.state_mut().inject_reply(agentbench::client::Reply::Overview(o));
    h.run_steps(6);
    (rig, h)
}

#[test]
fn long_header_chips_are_cut_and_wrap_to_a_new_row_instead_of_inside_themselves() {
    for size in [[1280.0, 800.0], [800.0, 800.0], [620.0, 800.0], [390.0, 844.0], [412.0, 900.0]] {
        let (_rig, mut h) = open_child_session(size, false);
        if h.query_by_label("status").is_some() {
            h.get_by_label("status").click();
            h.run_steps(6);
        }
        shot(&mut h, &format!("header-long-{}", size[0] as u32));
        let named = |n: &egui_kittest::kittest::AccessKitNode<'_>| n.label().or_else(|| n.value());
        let chips: Vec<(String, egui::Rect)> = h
            .query_all(By::new().predicate(move |n| {
                named(n).is_some_and(|l| {
                    ["chip ", "from ", "worktree on node ", "parent "].iter().any(|p| l.starts_with(p))
                })
            }))
            .map(|n| (named(&n.accesskit_node()).unwrap_or_default(), n.rect()))
            .collect();
        println!("CHIPS {size:?} {chips:#?}");
        for want in ["chip a-project", "chip issue-3715", "worktree on node ", "parent Desktop"] {
            assert!(
                chips.iter().any(|(l, _)| l.to_lowercase().starts_with(&want.to_lowercase())),
                "{size:?}: no chip {want}: {chips:?}"
            );
        }
        let line = chips.iter().map(|(_, r)| r.height()).fold(f32::INFINITY, f32::min);
        assert!(line < 30.0, "{size:?}: every chip is taller than a line: {chips:?}");
        for (label, rect) in &chips {
            assert!(rect.height() < 1.5 * line, "{size:?}: {label} is {} tall, a line is {line}", rect.height());
            assert!(rect.right() <= size[0] + 0.5, "{size:?}: {label} runs off the window at {rect:?}");
        }
        if size[0] >= 720.0 {
            let top = chips.iter().map(|(_, r)| r.top()).fold(f32::INFINITY, f32::min);
            let bottom = chips.iter().map(|(_, r)| r.bottom()).fold(0.0, f32::max);
            assert!(bottom - top < 6.0 * line * 1.5, "{size:?}: the chip rows are spread out over {}: {chips:?}", bottom - top);
        }
        for find in h.query_all_by_label("search chat").map(|n| n.rect()) {
            for (label, rect) in &chips {
                assert!(!rect.intersects(find), "{size:?}: {label} overlaps the keys: {rect:?} {find:?}");
            }
        }
    }
}

#[test]
fn a_child_of_the_supervisor_says_so() {
    let (_rig, h) = open_child_session([1280.0, 800.0], true);
    h.get_by_label("parent supervisor");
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
