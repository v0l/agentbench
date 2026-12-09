mod common;

use common::*;

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

#[test]
fn a_dropped_rig_closes_its_database() {
    drop(rig());
    let before = open_fds();
    for _ in 0..5 {
        drop(rig());
    }
    let after = open_fds();
    assert!(
        after <= before + 2,
        "five dropped rigs left {} more descriptors",
        after.saturating_sub(before)
    );
}
