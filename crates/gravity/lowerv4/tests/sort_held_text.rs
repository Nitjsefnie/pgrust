//! A sort's row keeps a text that a hash join's build holds by its address (src/ops/sort/held_text.rs), so that build's slot
//! lives until the sort's rows are read. Fixture tests/hashjoin/update-held-text.plan: an UPDATE by a window over a table
//! joined to a small one, whose text is a sort key; its statement is in it. A packed numeric has no bytes in that build, so in
//! plan order the row keeps a copy (tests/hashjoin/sort-packed-numeric.plan); nor has a dictionary's code, whose text is
//! the reading thread's render (tests/hashjoin/sort-coded-text.plan).
use gravity_abi::breaker::BreakerKind;
use gravity_lowerv4_it as common;

/// The fixture's text, its lowering and the fires of that lowering.
fn lowered(fixture: &str) -> (String, common::LoweredIn, String) {
    let p = common::manifest_dir().join("tests/hashjoin").join(fixture);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    fires::set(true);
    let l = common::lower_fixture(&text).expect("the fixture decomposes");
    let fired = fires::drain();
    fires::set(false);
    (text, l.unwrap_or_else(|e| panic!("refused: {e:?}")), fired)
}

#[test]
fn a_packed_numeric_of_a_build_is_copied_into_the_sorts_row() {
    let (_, l, fired) = gravity_decompose::effects::deny_all(|| lowered("sort-packed-numeric.plan"));
    let ir = common::pin_ir(&l);
    assert!(ir.contains("call_host rep_num_image"), "the build's numeric is rendered from its mantissa: {fired}");
    assert!(!fired.split(',').any(|f| f == "lower.sort.held_text"), "the row keeps the address of the frame's slot: {fired}");
    assert!(ir.contains("call_host sort_image_raw"), "the row holds a copy of the image: {fired}");
}

#[test]
fn a_text_a_build_keeps_as_a_code_is_copied_into_the_sorts_row() {
    let (_, l, fired) = lowered("sort-coded-text.plan");
    let ir = common::pin_ir(&l);
    assert!(fired.split(',').any(|f| f == "code.render"), "the build's text is rendered from its code: {fired}");
    assert!(!fired.split(',').any(|f| f == "lower.sort.held_text"), "the row keeps the address of a thread's render: {fired}");
    assert!(ir.contains("call_host sort_image_raw"), "the row holds a copy of the text: {fired}");
}

#[test]
fn a_build_lives_until_the_rows_that_point_into_it_are_read() {
    let (text, l, fired) = lowered("update-held-text.plan");
    let oid: u32 = text.lines().find_map(|l| l.strip_prefix("-- rel ")?.split_once(' ').filter(|(_, r)| r.starts_with("ht_f "))?.0.parse().ok()).expect("the small table's line");
    assert!(fired.split(',').any(|f| f == "lower.sort.held_text"), "the text is copied: {fired}");
    let ps = &l.descs.pipelines;
    let of = |rel: u32| ps.iter().position(|p| p.breaker().is_some_and(|b| b.kind == BreakerKind::HashBuild) && usize::try_from(p.driving_site).is_ok_and(|s| l.descs.sites[s].relation == rel));
    let build = of(oid).expect("the small table's build");
    let sort = ps.iter().find_map(|p| p.breaker().filter(|b| b.kind == BreakerKind::Sort)).expect("the window's sort").slot;
    let reader = ps.iter().rposition(|p| p.consumes.contains(&sort)).expect("the sort's reader");
    assert!(ps[build].live_through >= reader as i16, "the build lives through pipeline {}, its texts are read in {reader}", ps[build].live_through);
    assert!(ps.iter().enumerate().all(|(i, p)| i == build || p.live_through < 0), "no other slot is held");
}
