use gravity_lowerv4_it as common;
use gravity_program::protos::{members_in, ProtoKind, WINDOW_PRODUCERS_AHEAD, WINDOW_PULLED};

/// Pulled, its sort ahead, the pipelines a pull runs.
fn fill(name: &str) -> (bool, bool, usize) {
    let p = common::manifest_dir().join("tests/window").join(name);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let l = common::lower_fixture(&text)
        .expect("the fixture decomposes")
        .unwrap_or_else(|e| panic!("refused: {e:?}"));
    let protos = &l.descs.v4.protos;
    let w = protos
        .iter()
        .find(|p| p.kind == ProtoKind::Window)
        .expect("a window");
    let has = |bit: u64| w.arg & bit != 0;
    let run = members_in(&l.descs.pipelines, protos, w.pipeline as usize)
        .members
        .len();
    (has(WINDOW_PULLED), has(WINDOW_PRODUCERS_AHEAD), run)
}

#[test]
fn a_window_over_a_sort_pulls_its_rows() {
    assert_eq!(fill("over-sort.plan"), (true, true, 1));
}

/// Two sorts, one slot number.
#[test]
fn a_reader_that_sorts_leaves_the_run_alone() {
    assert_eq!(fill("over-sort-sorted.plan"), (true, true, 1));
}

#[test]
fn the_other_windows_keep_their_eager_fill() {
    for name in ["over-sort-folds.plan", "over-sort-init.plan"] {
        assert!(!fill(name).0, "{name}");
    }
}
