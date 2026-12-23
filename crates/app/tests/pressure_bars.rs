use agentbench::App;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

mod common;
use common::*;

const LONG: &str =
    "Compare the basalt and granite tolerances across every supplier quote in the shared drive";

fn area(
    name: &str,
    level: f64,
    state: &str,
    text: &str,
    top: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({"area": name, "level": level, "state": state, "text": text, "of": "41G used", "ours": 0.5, "top": top})
}

fn session_top(sid: &serde_json::Value) -> serde_json::Value {
    serde_json::json!([{
        "kind": "session", "session_id": sid, "title": LONG, "project": "agentbench", "issue": 2043,
        "name": "00000000", "share": 0.34, "value_text": "14G", "detail": "peak 20G, mem stall 4%"
    }, {
        "kind": "process", "name": "glm-server", "pid": 4242, "owner": "kieran", "share": 0.3, "value_text": "12G"
    }])
}

fn overview(pressure_state: &str, disk: bool) -> (serde_json::Value, serde_json::Value) {
    let mut o = recorded_overview();
    let sid = o["sessions"][0]["id"].clone();
    o["supervisor"] = sid.clone();
    let hot = pressure_state != "ok";
    let mut worker = o["sessions"][0].clone();
    worker["id"] = "00000000-0000-4000-8000-0000000000a1".into();
    worker["title"] = LONG.into();
    o["sessions"].as_array_mut().unwrap().push(worker.clone());
    let top = if hot { session_top(&worker["id"]) } else { serde_json::json!([]) };
    o["autopilot"] = serde_json::json!({
        "enabled": true, "cap": 8, "project_cap": 5, "stuck_minutes": 15, "max_nudges": 2, "idle": false, "workers": 2,
        "disk_low_free": if disk { 12_000_000_000u64 } else { 0 },
        "pressure": {
            "enabled": true, "state": pressure_state, "reason": "memory: session #2043 14G of 41G used",
            "ignored": "ignored: /core (not used by workers), io busy on core 99 percent",
            "since": 1, "effective_cap": 4, "configured_cap": 8, "readings": {"known": true},
            "areas": [
                area("cpu", 0.12, "ok", "load 0.4", serde_json::json!([])),
                area("memory", 0.3, pressure_state, "3 GB free", top),
                area("io", 0.05, "ok", "nvme1n1 5%", serde_json::json!([])),
                area("swap", 0.7, "ok", "swap 70%", serde_json::json!([]))
            ]
        }
    });
    (o, sid)
}

fn open(size: [f32; 2], o: serde_json::Value, sid: serde_json::Value) -> Harness<'static, App> {
    let mut h = harness_at(canned_server(o.to_string()), size);
    until(&mut h, "the overview", |h| h.state().autopilot().is_some());
    let sid: agentbench_core::SessionId = serde_json::from_value(sid).unwrap();
    h.state_mut().open_supervisor_chat(sid);
    h.run_steps(5);
    if size[0] < 720.0 {
        h.get_by_label("status").click();
        h.run_steps(5);
    }
    h
}

#[test]
fn the_pressure_line_rows_show_the_reading_and_fit_at_desktop_and_phone_width() {
    for width in [1280.0, 390.0] {
        let (mut o, sid) = overview("ok", false);
        o["autopilot"]["pressure_disk_pct"] = 90.0.into();
        o["autopilot"]["pressure_cpu_pct"] = 80.0.into();
        o["autopilot"]["pressure_ram_pct"] = 80.0.into();
        o["autopilot"]["pressure_hold_secs"] = 60.into();
        o["autopilot"]["pressure"]["measures"] = serde_json::json!([
            {"measure": "disk", "ten": 49.0, "sixty": 40.0, "line": 90.0, "note": ""},
            {"measure": "cpu", "ten": 11.0, "sixty": 10.0, "line": 80.0, "note": ""},
            {"measure": "ram", "ten": null, "sixty": null, "line": 80.0, "note": "no reading"}
        ]);
        let mut h = open([width, 844.0], o, sid);
        h.get_by_label("expand supervisor panels").click();
        h.run_steps(5);
        shot(&mut h, &format!("pressure-lines-{}", width as u32));
        for text in ["disk 49 now, line 90", "cpu 11 now, line 80", "ram no reading, line 80", "hold 60 s over the line"] {
            let n = h.query_by_label_contains(text).unwrap_or_else(|| panic!("{text} at {width}"));
            let r = n.rect();
            assert!(r.min.x >= 0.0 && r.max.x <= width + 0.5, "{text} inside the window at {width}: {r:?}");
        }
        for label in ["disk pressure line", "cpu pressure line", "ram pressure line", "pressure hold seconds", "reset disk pressure"] {
            let r = h.get_by_label(label).rect();
            assert!(r.max.x <= width + 0.5 && r.width() >= 20.0, "{label} fits at {width}: {r:?}");
        }
        assert!(h.query_by_label("reset cpu pressure").is_none(), "a line at the default has no reset");
    }
}

#[test]
fn the_bars_fit_at_eight_widths_without_overlap_or_overflow() {
    for width in [1280.0, 1000.0, 720.0, 600.0, 412.0, 390.0, 320.0, 260.0] {
        let (o, sid) = overview("pressure", false);
        let mut h = open([width, 844.0], o, sid);
        shot(&mut h, &format!("pressure-bars-{}", width as u32));
        let toggle = h.get_by_label("autopilot toggle").rect();
        assert!(toggle.max.x <= width + 0.5, "pause key on screen at {width}: {toggle:?}");
        assert!(
            toggle.height() < 60.0,
            "pause key is not squeezed into a column at {width}: {toggle:?}"
        );
        let found: Vec<_> = ["cpu ok", "memory pressure", "io ok", "swap ok"]
            .iter()
            .filter_map(|l| h.query_by_label_contains(l).map(|n| (l.to_string(), n)))
            .collect();
        let rects: Vec<(String, egui::Rect)> =
            found.iter().map(|(l, n)| (l.clone(), n.rect())).collect();
        if width >= 300.0 {
            assert_eq!(rects.len(), 4, "four bars at {width}");
            for (l, r) in &rects {
                assert!(
                    r.min.x >= 0.0 && r.max.x <= width + 0.5,
                    "{l} inside the window at {width}: {r:?}"
                );
                assert!(r.width() >= 100.0, "{l} is readable at {width}: {r:?}");
            }
            for (i, (a, ra)) in rects.iter().enumerate() {
                for (b, rb) in &rects[i + 1..] {
                    assert!(
                        !ra.shrink(0.5).intersects(rb.shrink(0.5)),
                        "{a} and {b} overlap at {width}: {ra:?} {rb:?}"
                    );
                }
            }
            if width >= 1000.0 {
                let y = rects[0].1.min.y;
                assert!(
                    rects.iter().all(|(_, r)| (r.min.y - y).abs() < 1.0),
                    "one row of bars at {width}"
                );
            } else {
                let ys: std::collections::BTreeSet<i32> =
                    rects.iter().map(|(_, r)| r.min.y as i32).collect();
                assert!(ys.len() <= 2, "two bars per row at {width}: {ys:?}");
            }
        } else {
            assert!(rects.is_empty(), "dots instead of bars at {width}: {rects:?}");
            h.get_by_label("host pressure");
        }
        assert!(
            h.query_by_label_contains("scaled to 4 of 8: ").is_none(),
            "no long pressure sentence at {width}"
        );
    }
}

#[test]
fn clicking_a_bar_lists_the_top_contributors_and_opens_the_session() {
    let (o, sid) = overview("pressure", false);
    let mut h = open([1280.0, 800.0], o, sid.clone());
    assert!(h.query_by_label("open session").is_none());
    h.get_by_label_contains("memory pressure").click();
    run_settled(&mut h, 4);
    shot(&mut h, "pressure-bars-expanded");
    h.get_by_label_contains("34%");
    h.get_by_label_contains("glm-server");
    assert!(h.query_by_label_contains("not ours").is_some());
    h.get_by_label_contains("memory pressure").click();
    run_settled(&mut h, 4);
    assert!(h.query_by_label_contains("glm-server").is_none(), "a second click closes the list");
    h.get_by_label_contains("memory pressure").click();
    h.run_steps(4);
    until(&mut h, "the node", |h| h.query_by_label_contains("open session").is_some());
    let open_key = h.get_by_label_contains("open session");
    open_key.click();
    h.run_steps(4);
    let worker: agentbench_core::SessionId =
        "00000000-0000-4000-8000-0000000000a1".parse().unwrap();
    assert_eq!(h.state().open(), Some(worker));
    let _ = sid;
}

#[test]
fn clicking_a_bar_at_phone_width_lists_the_contributors() {
    for width in [390.0, 412.0] {
        let (o, sid) = overview("pressure", false);
        let mut h = open([width, 844.0], o, sid);
        h.get_by_label_contains("memory pressure").click();
        run_settled(&mut h, 4);
        shot(&mut h, &format!("pressure-bars-expanded-{}", width as u32));
        h.get_by_label_contains("glm-server");
        h.get_by_label_contains("open session");
    }
}

#[test]
fn a_bar_at_pressure_shows_its_culprit_and_the_others_do_not() {
    let (o, sid) = overview("pressure", false);
    let h = open([1280.0, 800.0], o, sid);
    assert!(
        h.query_by_label_contains("memory pressure, 30 percent, 3 GB free, #2043 14G").is_some()
    );
    assert!(h.query_by_label_contains("cpu ok, 12 percent, load 0.4, ").is_some());
}

#[test]
fn the_disk_bar_shows_when_a_disk_sample_is_flagged() {
    let (o, sid) = overview("ok", true);
    let h = open([1280.0, 800.0], o, sid);
    assert!(h.query_by_label_contains("disk pressure").is_some());
    let (o, sid) = overview("ok", false);
    let h = open([1280.0, 800.0], o, sid);
    assert!(h.query_by_label_contains("disk ").is_none());
}

#[test]
fn the_ignored_device_note_stays_on_one_line_at_phone_and_desktop_width() {
    for width in [1280.0, 390.0] {
        let (o, sid) = overview("pressure", false);
        let mut h = open([width, 844.0], o, sid);
        shot(&mut h, &format!("pressure-ignored-{}", width as u32));
        let note = h.get_by_label_contains("ignored: /core").rect();
        assert!(
            note.max.x <= width + 0.5 && note.height() < 20.0,
            "note on one line at {width}: {note:?}"
        );
        let _ = &mut h;
    }
}

#[test]
fn the_slots_line_shows_each_host_and_fits_at_desktop_and_phone_width() {
    let line = "9 of 10 slots: primary 4 (1 held back: memory 6 GB over its line (pressure_ram_pct 80)), i9 5";
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let (mut o, sid) = overview("pressure", false);
        o["autopilot"]["combined_cap"] = 9.into();
        o["autopilot"]["cap"] = 10.into();
        o["autopilot"]["host_caps"] = serde_json::json!([
            {"name": "primary", "state": "pressure", "status": "pressure", "online": true, "cap": 4, "configured": 5, "running": 3, "held_back": 1, "held_why": "memory 6 GB over its line (pressure_ram_pct 80)"},
            {"name": "i9", "state": "ok", "status": "ok", "online": true, "cap": 5, "configured": 5, "running": 1}
        ]);
        let mut h = open(size, o, sid);
        shot(&mut h, &format!("slots-{}", size[0] as u32));
        let r = h.get_by_label_contains("9 of 10 slots").rect();
        assert!(r.min.x >= 0.0 && r.max.x <= size[0] + 0.5, "slots line inside the window at {}: {r:?}", size[0]);
        assert!(h.state().autopilot().unwrap().slots_line().unwrap() == line);
        let toggle = h.get_by_label("autopilot toggle").rect();
        assert!(!toggle.intersects(r), "slots line clear of the pause key at {}: {toggle:?} {r:?}", size[0]);
    }
}

#[test]
fn an_older_server_without_host_rows_shows_no_slots_line() {
    let (o, sid) = overview("pressure", false);
    let h = open([1280.0, 800.0], o, sid);
    assert!(h.query_by_label_contains("slots").is_none());
    assert_eq!(h.state().autopilot().unwrap().slots_line(), None);
}

#[test]
fn an_older_server_without_areas_keeps_the_old_status_sentence() {
    let mut o = recorded_overview();
    let sid = o["sessions"][0]["id"].clone();
    o["supervisor"] = sid.clone();
    o["autopilot"] = serde_json::json!({
        "enabled": true, "cap": 8, "project_cap": 5, "stuck_minutes": 15, "max_nudges": 2, "idle": false, "workers": 2,
        "pressure": {"enabled": true, "state": "pressure", "reason": "io full 22%", "since": 1, "effective_cap": 4, "configured_cap": 8, "readings": {"known": true}}
    });
    let h = open([1280.0, 800.0], o, sid);
    assert!(h.query_by_label_contains("host pressure").is_none());
    assert_eq!(
        h.state().autopilot().unwrap().status_line(),
        "running, 2 of 8 workers; scaled to 4 of 8: io full 22%"
    );
}
