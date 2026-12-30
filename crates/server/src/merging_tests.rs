use agentbench_core::{Automation, MergePhase, ProjectPatch};

use crate::merging::{clear, enter, failed, shown};
use crate::store::Store;

#[test]
fn the_merge_state_is_kept_across_a_reopened_store() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let store = Store::open(&db).unwrap();
    let (project, tree) = crate::store::testing::project(&store, &dir.path().to_string_lossy());
    let ship = ProjectPatch { automation: Some(Some(Automation::Ship)), ..Default::default() };
    crate::autopilot::set_project(&store, project.id, &ship).unwrap();
    let session = store.add_session(tree.id, "native", "t", None, None).unwrap();
    store.add_verdict(session.id, None, None, "concluded_pass", "ok", None, "", session.id).unwrap();
    enter(&store, &session, MergePhase::Queued);
    enter(&store, &session, MergePhase::Testing);
    let since = shown(&store, &session).unwrap().since;
    drop(store);

    let store = Store::open(&db).unwrap();
    enter(&store, &session, MergePhase::Testing);
    let m = shown(&store, &session).unwrap();
    assert_eq!((m.phase, m.since), (MergePhase::Testing, since));
    assert_eq!(m.label(since + 90_000), format!("merging, testing {}", agentbench_core::span(90_000)));

    failed(&store, &session, "red\nmore");
    assert_eq!(shown(&store, &session).unwrap().label(0), "merge failed: red");
    clear(&store, session.id);
    assert_eq!(shown(&store, &session), None);
}
