use super::*;

/// Where two rows' leading words (`RowCmp::lead`) differ, they are in the order of the rows: a merge matches by them.
#[test]
fn leading_words_that_differ_order_the_rows() {
    let check = |run: *const SortRun, tbl: *const u32, what: &str| unsafe {
        let (rc, n, mut told) = (RowCmp::of(tbl), (*run).len as usize, 0);
        for (i, j) in (0..n).flat_map(|i| (0..n).map(move |j| (i, j))) {
            let (a, b) = ((*run).row(i), (*run).row(j));
            let o = rc.lead(a).cmp(&rc.lead(b));
            assert!(
                o == Ordering::Equal || o == rc.cmp(a, b),
                "{what}: rows {i} and {j}"
            );
            told += (o != Ordering::Equal) as usize;
        }
        assert!(
            told * 2 > n * n,
            "{what}: {told} of {} pairs told apart",
            n * n
        );
    };
    for (desc, nulls_first) in [(false, false), (true, false), (false, true), (true, true)] {
        for bpchar in [false, true] {
            let mut r = var_run(150, desc, bpchar, nulls_first, 0, 5);
            let what = format!("text desc {desc} bpchar {bpchar}"); // alloc: Cold
            check(
                r.as_mut_ptr() as *const SortRun,
                var_tbl(desc, bpchar).as_ptr(),
                &what,
            );
        }
        let (mut r, spec) = (
            fixed(150, 1 << 40, nulls_first, desc, 0, 9),
            fixed_spec(desc).0,
        );
        let tbl = [FIXED, 4, 0, 0, spec as u32, (spec >> 32) as u32];
        let what = format!("image desc {desc}"); // alloc: Cold
        check(r.as_mut_ptr() as *const SortRun, tbl.as_ptr(), &what);
    }
}
