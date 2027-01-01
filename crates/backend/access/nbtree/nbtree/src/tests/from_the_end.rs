//! Scans that start at an index's end.
use super::*;

thread_local! {
    static CHECKS: Cell<usize> = const { Cell::new(0) };
}

fn counted_int4gt(
    flinfo: Option<&mut FmgrInfo>,
    fcinfo: &mut FunctionCallInfoBaseData,
) -> PgResult<Datum> {
    CHECKS.with(|c| c.set(c.get() + 1));
    test_int4gt(flinfo, fcinfo)
}

/// The values above `low` of an index over 1 to 40, read in `dir`, and how often a tuple was checked.
fn above(low: i32, dir: ::types_scan::sdir::ScanDirection) -> (Vec<u32>, usize) {
    build_single_leaf_index(&(1..=40).collect::<Vec<i32>>());
    let cx = MemoryContext::new("t");
    let rel = index_rel(cx.mcx());
    prime_supportinfo(&rel);
    CHECKS.with(|c| c.set(0));
    let mut scan = begin_scan(
        cx.mcx(),
        &rel,
        &[key(1, low, counted_int4gt, BTGreaterStrategyNumber)],
    );
    let mut seen = Vec::new();
    while crate::btgettuple(&mut scan, dir).unwrap() {
        seen.push(ItemPointerGetBlockNumber(&scan.xs_heaptid) - 9);
    }
    crate::btendscan(&mut scan).unwrap();
    (seen, CHECKS.with(Cell::get))
}

#[test]
fn a_first_page_no_key_can_end_is_checked_at_its_ends_alone() {
    let _serial = install();
    assert_eq!(above(0, ForwardScanDirection), ((1..=40).collect(), 2));
    assert_eq!(above(5, ForwardScanDirection), ((6..=40).collect(), 2));
    // the key ends the backward scan: each tuple is checked, down to the first that fails
    assert_eq!(
        above(5, ::types_scan::sdir::BackwardScanDirection),
        ((6..=40).rev().collect(), 36)
    );
}

#[test]
fn qualless_scan_walks_from_the_endpoint() {
    let _serial = install();
    build_single_leaf_index(&[7, 8]);
    let cx = MemoryContext::new("t");
    let rel = index_rel(cx.mcx());

    let mut scan = begin_scan(cx.mcx(), &rel, &[]);
    let mut seen = Vec::new();
    while crate::btgettuple(&mut scan, ForwardScanDirection).unwrap() {
        seen.push(ItemPointerGetBlockNumber(&scan.xs_heaptid));
    }
    assert_eq!(seen, vec![10, 11]);
    crate::btendscan(&mut scan).unwrap();
    assert_eq!(PINS.with(Cell::get), 0);
}

#[test]
fn backward_scan_from_rightmost() {
    let _serial = install();
    build_single_leaf_index(&[7, 8, 9]);
    let cx = MemoryContext::new("t");
    let rel = index_rel(cx.mcx());

    let mut scan = begin_scan(cx.mcx(), &rel, &[]);
    let mut seen = Vec::new();
    while crate::btgettuple(&mut scan, ::types_scan::sdir::BackwardScanDirection).unwrap() {
        seen.push(ItemPointerGetBlockNumber(&scan.xs_heaptid));
    }
    assert_eq!(seen, vec![12, 11, 10]);
    crate::btendscan(&mut scan).unwrap();
    assert_eq!(PINS.with(Cell::get), 0);
}
