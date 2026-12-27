//! Each group with hosted states has an arena of its own, named by the group's producer (the Proto's `peer`): a SubPlan in an
//! aggregate's argument is planned once for each grouping set, and one copy's re-open resets that copy's states alone. Fixture
//! tests/agg/sets-subplan-arenas.plan: max() over a correlated max() under two sets; its statement is in it.
use gravity_abi::breaker::BreakerKind::{HashAgg, PlainAgg};
use gravity_lowerv4_it as common;
use gravity_program::protos::ProtoKind;

#[test]
fn each_copy_of_a_sets_subplan_has_its_own_arena() {
    let p = common::manifest_dir().join("tests/agg/sets-subplan-arenas.plan");
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let l = common::lower_fixture(&text).expect("the fixture decomposes").unwrap_or_else(|e| panic!("refused: {e:?}"));
    let arenas: Vec<_> = l.descs.v4.protos.iter().filter(|p| p.kind == ProtoKind::AggArena).collect();
    let kinds: Vec<_> = arenas.iter().map(|a| l.descs.pipelines[a.peer as usize].breaker().map(|b| b.kind)).collect();
    // the set (k)'s SubPlan and its keyed group, then the empty set's SubPlan and its plain fold
    assert_eq!(kinds, [Some(PlainAgg), Some(HashAgg), Some(PlainAgg), Some(PlainAgg)], "{arenas:?}");
    assert!(arenas.iter().all(|a| a.pipeline == a.peer), "declared by the pipeline that fills its group: {arenas:?}");
    assert!((1..arenas.len()).all(|i| arenas[..i].iter().all(|a| a.peer != arenas[i].peer)), "one arena a group: {arenas:?}");
    let sub = arenas[0].arg as u32;
    assert_eq!(arenas.iter().filter(|a| a.arg as u32 == sub).count(), 2, "the SubPlan's two copies are of one plan node: {arenas:?}");
}
