use egui_kittest::kittest::Queryable;

mod common;
use common::*;

const CHIP: &str = "from main @ abc12345";

#[test]
fn the_session_header_names_the_base_a_worktree_was_made_from() {
    for size in [[1280.0, 720.0], [390.0, 844.0]] {
        let rig = rig();
        let trees = rig.store.worktrees(None).unwrap();
        let side = trees.iter().find(|w| w.branch.as_deref() == Some("fix-login")).unwrap();
        let plain = trees.iter().find(|w| w.branch.as_deref() == Some("request-log")).unwrap();
        rig.store.set_worktree_base(side.id, "main @ abc12345").unwrap();
        let with = rig.store.sessions().unwrap().into_iter().find(|s| s.worktree_id == side.id).unwrap();
        let without = rig.store.add_session(plain.id, "echo", "no base here", None, None).unwrap();

        let mut h = harness_at(rig.url.clone(), size);
        until(&mut h, "the overview", |h| {
            h.state().overview().is_some_and(|o| o.worktrees.iter().any(|w| w.base.is_some()))
        });
        h.state_mut().open_session(without.id, without.project_id);
        until(&mut h, "the session without a base", |h| h.state().open() == Some(without.id));
        run_settled(&mut h, 6);
        assert!(h.query_by_label(CHIP).is_none(), "{size:?}: nothing for a worktree with no recorded base");

        h.state_mut().open_session(with.id, with.project_id);
        until(&mut h, "the session with a base", |h| h.state().open() == Some(with.id));
        if size[0] < 600.0 {
            assert!(h.query_by_label(CHIP).is_none(), "{size:?}: collapsed until the status key is tapped");
            h.get_by_label("status").click();
            h.run_steps(5);
        }
        until(&mut h, "the base chip", |h| h.query_by_label(CHIP).is_some());
        let chip = h.get_by_label(CHIP).rect();
        assert!(chip.left() >= 0.0 && chip.right() <= size[0], "{size:?}: the chip runs off screen: {chip:?}");
        shot(&mut h, &format!("worktree-base-{}", size[0] as u32));
    }
}
