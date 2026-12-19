mod common;

use agentbench::App;
use common::*;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};

fn save_is_enabled(h: &Harness<'_, App>) -> bool {
    !h.get_by_label("save").accesskit_node().is_disabled()
}

fn remote_settings_with_empty_agent(size: [f32; 2]) -> (Rig, Harness<'static, App>) {
    let rig = rig();
    let mut h = harness_at(rig.url.clone(), size);
    until(&mut h, "the overview", |h| h.state().overview().is_some());
    h.state_mut().open_settings_page("general");
    until(&mut h, "the agent settings", |h| h.state().settings_loaded() == Some(true));
    h.state_mut().settings_set_agent_model("", "");
    h.state_mut().settings_set_server("", "");
    h.run_steps(3);
    (rig, h)
}

#[test]
fn a_remote_server_saves_with_an_empty_agent_model_at_every_width() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let (_rig, mut h) = remote_settings_with_empty_agent(size);
        assert!(!save_is_enabled(&h), "no address and token yet at {size:?}");
        h.get_by_label_contains("server address and token needed");
        h.state_mut().settings_set_server("https://foreman.harkin.network", "t0k3n-t0k3n-t0k3n-t0k3n");
        h.run_steps(3);
        assert!(save_is_enabled(&h), "address and token filled at {size:?}");
        shot(&mut h, &format!("settings-remote-save-{}", size[0] as u32));
        h.state_mut().settings_set_server("https://foreman.harkin.network", "");
        h.run_steps(3);
        assert!(!save_is_enabled(&h), "no token at {size:?}");
        h.get_by_label_contains("server address and token needed");
    }
}

#[test]
fn a_pasted_pairing_link_enables_save_with_an_empty_agent_model() {
    let (_rig, mut h) = remote_settings_with_empty_agent([1280.0, 800.0]);
    h.get_all_by_label("https://agentbench.example.com").next().unwrap().click();
    h.run_steps(2);
    h.event(egui::Event::Paste("agentbench://pair?url=https%3A%2F%2Fforeman.harkin.network&token=abc123".into()));
    h.run_steps(4);
    assert!(save_is_enabled(&h));
}

#[test]
fn the_add_workspace_key_says_why_it_is_off_at_every_width() {
    for size in [[1280.0, 800.0], [390.0, 844.0]] {
        let rig = rig();
        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| h.state().overview().is_some());
        h.state_mut().open_add_workspace_form();
        h.run_steps(3);
        until_label(&mut h, "add");
        assert!(h.get_by_label("add").accesskit_node().is_disabled());
        h.get_by_label_contains("a server address and token needed");
    }
}

#[test]
fn this_machine_saves_with_an_empty_agent_model_and_the_agent_page_says_what_it_needs() {
    let (_rig, mut h) = remote_settings_with_empty_agent([1280.0, 800.0]);
    h.state_mut().settings_use_this_machine();
    h.run_steps(3);
    assert!(save_is_enabled(&h));
    h.state_mut().settings_page("agent");
    h.run_steps(3);
    until(&mut h, "the node", |h| h.query_by_label_contains("model address and name needed to save the agent").is_some());
    h.get_by_label_contains("model address and name needed to save the agent");
    shot(&mut h, "settings-agent-incomplete");
}
