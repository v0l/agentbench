use agentbench::App;
use egui_kittest::Harness;
use egui_kittest::kittest::NodeT as _;
use egui_kittest::kittest::Queryable;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

mod common;
use common::*;

struct Fake {
    addr: String,
    drains: Arc<AtomicUsize>,
    forgets: Arc<AtomicUsize>,
    nodes_asked: Arc<AtomicUsize>,
}

const GB: u64 = 1 << 30;

fn nodes_body(forgotten: bool, api: u32) -> String {
    let mut all = nodes_json();
    if api == 27 {
        all[0]["disks"] = serde_json::json!([{"label": "temp", "path": "/home/b/.cache/agentbench/tmp", "free": 31 * GB, "total": 100 * GB}]);
    }
    if api >= 32 {
        all[0]["running"] = 1.into();
        all[0]["cap"] = 4.into();
        all[0]["last_placed"] = true.into();
        all[1]["running"] = 2.into();
        all[1]["cap"] = 3.into();
        all[0]["caps"] = serde_json::json!(["node-proxy", "fonts", "ram_gb:64"]);
        all[0]["caps_missing"] = serde_json::json!(["gpu: this node has no GPU"]);
        all[1]["caps"] = serde_json::json!(["node-proxy", "gpu", "gpu_run", "data_disk"]);
    }
    if api >= 28 {
        all.as_array_mut().unwrap().push(serde_json::json!({
            "id": 4, "name": "old-mac", "version": "0.11.0", "os": "macos", "arch": "aarch64",
            "revoked": true, "state": "unknown", "reason": "revoked"
        }));
        if forgotten {
            all.as_array_mut().unwrap().retain(|n| n["id"] != 4);
        }
    }
    if api >= 32 {
        for n in all.as_array_mut().unwrap() {
            if n["id"] == 3 || n["id"] == 4 {
                n["caps"] = serde_json::json!(["node-proxy", "fonts", "gpu"]);
                n["caps_missing"] = serde_json::json!(["android: no Android SDK on this node"]);
            }
        }
    }
    all.to_string()
}

fn nodes_json() -> serde_json::Value {
    serde_json::json!([
        {
            "id": 1, "name": "build-1", "version": "0.12.0", "os": "linux", "arch": "x86_64",
            "online": true, "state": "ok", "sessions": 1, "disk_free": 312 * GB,
            "readings": {"known": true, "mem_available": 41 * GB, "swap_used": 0, "swap_total": 8 * GB, "load_per_core": 0.4}
        },
        {
            "id": 2, "name": "gpu-box", "version": "0.12.0", "os": "linux", "arch": "x86_64",
            "online": true, "state": "pressure", "reason": "memory pressure 31% over 60 s", "sessions": 1,
            "disk_free": 88 * GB, "gpus": ["RTX 4090"],
            "readings": {"known": true, "mem_available": 6 * GB, "swap_used": 2 * GB, "swap_total": 8 * GB, "load_per_core": 1.3}
        },
        {
            "id": 3, "name": "laptop", "version": "0.12.0", "os": "linux", "arch": "x86_64",
            "online": false, "lost": true, "state": "unknown", "reason": "node lost", "sessions": 1
        }
    ])
}

fn overview_body(api: u32) -> String {
    let mut o = recorded_overview();
    o["api_version"] = api.into();
    let template = o["sessions"][0].clone();
    let names = [("build-1", "Fix the login loop", "11111111-1111-4111-8111-111111111111"), ("gpu-box", "Perf pass", "22222222-2222-4222-8222-222222222222"), ("laptop", "Draft the release notes", "33333333-3333-4333-8333-333333333333"), ("", "Write a README", "44444444-4444-4444-8444-444444444444")];
    let mut sessions = Vec::new();
    for (node, title, id) in names {
        let mut s = template.clone();
        s["id"] = id.into();
        s["title"] = title.into();
        s["node"] = node.into();
        sessions.push(s);
    }
    o["sessions"] = sessions.into();
    o["worktrees"][0]["node_name"] = "laptop".into();
    o.to_string()
}

fn fake(api: u32, nodes_supported: bool) -> Fake {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let drains = Arc::new(AtomicUsize::new(0));
    let asked = Arc::new(AtomicUsize::new(0));
    let (d, a) = (drains.clone(), asked.clone());
    let forgets = Arc::new(AtomicUsize::new(0));
    let f2 = forgets.clone();
    let overview = overview_body(api);
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let (d, a, overview) = (d.clone(), a.clone(), overview.clone());
            let f2 = f2.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let (code, body) = if head.starts_with("GET /api/overview") {
                    ("200 OK", overview)
                } else if head.starts_with("GET /api/nodes") {
                    a.fetch_add(1, Ordering::SeqCst);
                    if nodes_supported { ("200 OK", nodes_body(f2.load(Ordering::SeqCst) > 0, api)) } else { ("404 Not Found", "{}".into()) }
                } else if head.starts_with("POST /api/nodes/4/forget") {
                    f2.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", r#"{"id":4,"name":"old-mac","placements_removed":2,"orphans_removed":2}"#.into())
                } else if head.starts_with("POST /api/nodes/2/drain") {
                    d.fetch_add(1, Ordering::SeqCst);
                    let mut n = nodes_json();
                    n[1]["drained"] = true.into();
                    ("200 OK", n[1].to_string())
                } else if head.starts_with("POST /api/nodes/link") {
                    ("200 OK", r#"{"link":"agentbench://node.example/link?t=abc","name":"build-2","expires_at":1}"#.into())
                } else if head.starts_with("GET /api/changes") {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    ("200 OK", r#"{"cursor":1,"changes":[]}"#.into())
                } else {
                    ("404 Not Found", r#"{"error":"no such route"}"#.into())
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 {code}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    Fake { addr, drains, forgets, nodes_asked: asked }
}

fn open(size: [f32; 2], f: &Fake) -> Harness<'static, App> {
    let mut h = harness_at(f.addr.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_nodes();
    until(&mut h, "the nodes", |h| h.state().nodes_shown() == 3);
    h
}

fn sideways(h: &Harness<'_, App>, size: [f32; 2]) -> Vec<String> {
    h.root()
        .children_recursive()
        .filter(|n| n.accesskit_node().bounding_box().is_some())
        .filter(|n| n.rect().left() < -0.5 || n.rect().right() > size[0] + 0.5)
        .map(|n| format!("{:?} {:?} {:?}", n.accesskit_node().role(), n.accesskit_node().label(), n.rect()))
        .collect()
}

#[test]
fn two_nodes_and_a_lost_one_show_their_state_and_readings() {
    let f = fake(27, true);
    let mut h = open([1280.0, 800.0], &f);
    shot(&mut h, "nodes-1280");
    h.get_by_label("build-1 ok");
    h.get_by_label("gpu-box pressure");
    h.get_by_label("laptop node lost");
    h.get_by_label("gpu-box reason memory pressure 31% over 60 s");
    h.get_by_label("gpu-box ram free 6.0 GB");
    h.get_by_label("build-1 disk free 312 GB");
    h.get_by_label("build-1 temp free 31 GB / 100 GB");
    h.get_by_label("build-1 swap 0.0 GB / 8.0 GB");
    h.get_by_label("build-1 load 0.4 / core");
    h.get_by_label("node session Fix the login loop");
    h.get_by_label("node session Draft the release notes");
    h.get_by_label("pair a node");
}

#[test]
fn rows_carry_a_node_badge_and_a_lost_node_shows_node_lost() {
    let f = fake(26, true);
    let mut h = open([1280.0, 800.0], &f);
    h.state_mut().set_tab_chat();
    h.run_steps(4);
    until(&mut h, "the node", |h| h.query_by_label_contains("chat Fix the login loop, on build-1").is_some());
    h.get_by_label_contains("chat Fix the login loop, on build-1");
    h.get_by_label_contains("chat Draft the release notes, on laptop, node lost");
    assert!(h.query_by_label_contains("chat Write a README, on").is_none());
    let sid: agentbench_core::SessionId = serde_json::from_value(serde_json::json!("11111111-1111-4111-8111-111111111111")).unwrap();
    h.state_mut().open_session(sid, 1);
    h.run_steps(5);
    until(&mut h, "the node", |h| h.query_by_label_contains("worktree on node laptop node lost").is_some());
    h.get_by_label_contains("worktree on node laptop node lost");
}

#[test]
fn drain_calls_the_api() {
    let f = fake(26, true);
    let mut h = open([1280.0, 800.0], &f);
    h.get_by_label("drain gpu-box").click();
    h.run_steps(3);
    until(&mut h, "the drain", |_| f.drains.load(Ordering::SeqCst) == 1);
    assert_eq!(f.drains.load(Ordering::SeqCst), 1);
}

#[test]
fn the_pairing_link_is_shown() {
    let f = fake(26, true);
    let mut h = open([1280.0, 800.0], &f);
    h.get_by_label("pair a node").click();
    h.run_steps(3);
    click_label(&mut h, "make link");
    until_label(&mut h, "pairing link");
    shot(&mut h, "nodes-link");
}

#[test]
fn each_node_shows_running_over_cap_and_the_last_placed_marker_at_both_widths() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let f = fake(32, true);
        let mut h = harness_at(f.addr.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_nodes();
        until(&mut h, "the nodes", |h| h.state().nodes_shown() == 4);
        h.run_steps(3);
        until_label(&mut h, "build-1 workers 1 of 4");
        h.get_by_label("build-1 workers 1 of 4");
        h.get_by_label("gpu-box workers 2 of 3");
        h.get_by_label("build-1 placed last placed");
        assert!(h.query_by_label("gpu-box placed last placed").is_none());
        assert!(h.query_by_label_contains("laptop workers").is_none());
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "nodes at {size:?}: {bad:?}");
        shot(&mut h, &format!("nodes-spread-{}", size[0] as u32));
    }
}

#[test]
fn each_node_lists_its_caps_and_what_it_was_found_to_lack_at_both_widths() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let f = fake(32, true);
        let mut h = harness_at(f.addr.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_nodes();
        until(&mut h, "the nodes", |h| h.state().nodes_shown() == 4);
        h.run_steps(3);
        until(&mut h, "the node", |h| h.query_by_label_contains("build-1 about").is_some());
        h.get_by_label_contains("build-1 about");
        h.get_by_label_contains("caps fonts, ram_gb:64");
        h.get_by_label_contains("gpu-box about");
        h.get_by_label_contains("caps gpu, gpu_run, data_disk");
        h.get_by_label_contains("build-1 about");
        h.get_by_label_contains("lacks gpu: this node has no GPU");
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "nodes at {size:?}: {bad:?}");
        shot(&mut h, &format!("nodes-caps-{}", size[0] as u32));
    }
}

#[test]
fn on_a_phone_nothing_is_cut_off() {
    for size in [[390.0, 844.0], [360.0, 800.0]] {
        let f = fake(26, true);
        let mut h = open(size, &f);
        h.run_steps(3);
        shot(&mut h, &format!("nodes-{}", size[0] as u32));
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "nodes at {size:?}: {bad:?}");
        h.get_by_label("drain gpu-box");
        h.get_by_label("pair a node");
    }
}

#[test]
fn forget_shows_on_revoked_and_offline_cards_only_and_confirms_before_sending() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let f = fake(28, true);
        let mut h = harness_at(f.addr.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_nodes();
        until(&mut h, "the nodes", |h| h.state().nodes_shown() == 4);
        h.run_steps(3);
        let tag = size[0] as u32;
        shot(&mut h, &format!("forget-list-{tag}"));
        h.get_by_label("forget old-mac");
        h.get_by_label("forget laptop");
        assert!(h.query_by_label("forget build-1").is_none());
        assert!(h.query_by_label("forget gpu-box").is_none());
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "nodes at {size:?}: {bad:?}");

        click_label(&mut h, "forget old-mac");
        h.get_by_label_contains("FORGET OLD-MAC?");
        shot(&mut h, &format!("forget-modal-{tag}"));
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "modal at {size:?}: {bad:?}");
        click_label(&mut h, "keep it");
        h.run_steps(5);
        assert_eq!(f.forgets.load(Ordering::SeqCst), 0);
        assert!(h.query_by_label("forget old-mac").is_some());

        click_label(&mut h, "forget old-mac");
        click_label(&mut h, "forget");
        until(&mut h, "the forget", |_| f.forgets.load(Ordering::SeqCst) == 1);
        until(&mut h, "the card to go", |h| h.state().nodes_shown() == 3);
        assert!(h.query_by_label("forget old-mac").is_none());
        shot(&mut h, &format!("forget-after-{tag}"));
    }
}

#[test]
fn forget_and_its_confirmation_work_on_cards_that_carry_caps_and_caps_missing() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let f = fake(32, true);
        let mut h = harness_at(f.addr.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_nodes();
        until(&mut h, "the nodes", |h| h.state().nodes_shown() == 4);
        h.run_steps(3);
        until(&mut h, "the node", |h| h.query_by_label_contains("old-mac about").is_some());
        h.get_by_label_contains("old-mac about");
        assert_eq!(h.query_all_by_label_contains("lacks android").count(), 2);
        h.get_by_label("forget old-mac");
        h.get_by_label("forget laptop");
        assert!(h.query_by_label("forget build-1").is_none());
        assert!(h.query_by_label("forget gpu-box").is_none());
        h.get_by_label("forget old-mac").scroll_to_me();
        h.run_steps(3);
        click_label(&mut h, "forget old-mac");
        h.get_by_label_contains("FORGET OLD-MAC?");
        let bad = sideways(&h, size);
        assert!(bad.is_empty(), "modal at {size:?}: {bad:?}");
        click_label(&mut h, "forget");
        until(&mut h, "the forget", |_| f.forgets.load(Ordering::SeqCst) == 1);
    }
}

#[test]
fn a_server_below_the_forget_capability_shows_no_forget_button() {
    let f = fake(27, true);
    let mut h = open([1280.0, 800.0], &f);
    run_settled(&mut h, 3);
    assert!(h.query_by_label("forget laptop").is_none());
}

#[test]
fn a_server_below_the_capability_hides_the_view() {
    let f = fake(25, true);
    let mut h = harness(f.addr.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    run_settled(&mut h, 4);
    assert!(h.query_by_label("NODES").is_none());
    assert_eq!(f.nodes_asked.load(Ordering::SeqCst), 0);
}

#[test]
fn a_missing_nodes_endpoint_is_not_an_error() {
    let f = fake(26, false);
    let mut h = harness(f.addr.clone());
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_nodes();
    run_settled(&mut h, 6);
    assert_eq!(h.state().nodes_shown(), 0);
    assert!(h.query_by_label_contains("unexpected reply").is_none());
}
