use agentbench::App;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

mod common;
use common::*;

fn open_from_drawer(h: &mut Harness<'_, App>) -> agentbench_core::SessionId {
    until(h, "the overview", |h| h.state().overview().is_some_and(|o| o.projects.len() >= 24));
    h.state_mut().open_supervisor();
    let sid = until_supervisor(h);
    h.state_mut().open_supervisor_chat(sid);
    until(h, "the triage", |h| {
        h.state().overview().and_then(|o| o.triage.as_ref()).is_some_and(|t| t.proposals.len() == 5)
    });
    h.run_steps(6);
    sid
}

fn until_supervisor(h: &mut Harness<'_, App>) -> agentbench_core::SessionId {
    until(h, "the supervisor", |h| h.state().supervisor_chat().is_some());
    h.state().supervisor_chat().unwrap()
}

#[test]
fn the_phone_status_line_expands_to_the_panels() {
    let rig = rig();
    crowd_the_supervisor(&rig);
    let mut h = harness_at(rig.url.clone(), [390.0, 844.0]);
    open_from_drawer(&mut h);
    assert!(h.query_by_label("autopilot toggle").is_none());
    h.get_by_label("status").click();
    h.run_steps(5);
    assert!(h.query_by_label("autopilot toggle").is_some(), "the autopilot keys are one tap away");
}

#[test]
fn the_phone_transcript_gets_most_of_the_screen() {
    for size in [[390.0, 844.0], [412.0, 900.0]] {
        let rig = rig();
        crowd_the_supervisor(&rig);
        let mut h = harness_at(rig.url.clone(), size);
        let sid = open_from_drawer(&mut h);
        shot(&mut h, &format!("phone-chat-{}", size[0] as u32));
        let view = h.state().transcript_view_height(sid);
        println!("PHONE {size:?} transcript {view:.0} of {:.0}", size[1]);
        assert!(view >= size[1] * 0.5, "transcript is {view}px of {}px", size[1]);
    }
}
