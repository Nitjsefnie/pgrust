use super::*;

#[test]
fn a_run_sealed_in_pieces_joins_into_the_bytes_of_one_sealed_whole() {
    let pieces = |run: *const SortRun, cmp: &dyn Fn(*const u8, *const u8) -> Ordering| unsafe {
        let (len, step) = ((*run).len as usize, (*run).piece() as usize);
        assert_ne!((*run).pad[2] & SORTRUN_PIECES, 0);
        assert!(
            step < len
                && (1..len)
                    .all(|i| i % step == 0
                        || cmp((*run).row(i - 1), (*run).row(i)) != Ordering::Greater),
            "each piece in order"
        );
        assert!(
            (1..len).any(|i| cmp((*run).row(i - 1), (*run).row(i)) == Ordering::Greater),
            "the run is not"
        );
    };
    const ROWS: usize = 100_000;
    let mut arena = vec![0u64; 1 << 20]; // alloc: Cold
    let (mut ctx, spec) = (arena_ctx(&mut arena), fixed_spec(true));
    ctx.width = 2;
    let (mut whole, mut cut) = (
        fixed(ROWS, 1 << 20, true, true, 0, 3),
        fixed(ROWS, 1 << 20, true, true, 0, 3),
    );
    unsafe {
        let (a, b) = (
            whole.as_mut_ptr() as *mut SortRun,
            cut.as_mut_ptr() as *mut SortRun,
        );
        assert_eq!(
            (
                seal(&mut ctx, a, 4, spec),
                seal_for_merge(&mut ctx, b, 4, spec)
            ),
            (0, 0)
        );
        pieces(b, &|x, y| cmp_rows(2, spec, x, y));
        RunShape::fixed(FIXED, 4, spec.0).join_pieces(b);
        assert!(whole == cut, "fixed rows");
    }
    let tbl = var_tbl(false, false);
    let make = || var_run(ROWS, false, false, false, 0, 3);
    let (mut whole, mut cut) = (make(), make());
    unsafe {
        let (a, b) = (
            whole.as_mut_ptr() as *mut SortRun,
            cut.as_mut_ptr() as *mut SortRun,
        );
        assert_eq!(
            (
                seal_var(&mut ctx, a, tbl.as_ptr()),
                seal_var_for_merge(&mut ctx, b, tbl.as_ptr())
            ),
            (0, 0)
        );
        let cmp = RowCmp::of(tbl.as_ptr());
        pieces(b, &|x, y| cmp.cmp(x, y));
        RunShape {
            cmp,
            rb: VAR as usize,
            var: var_shape(tbl.as_ptr()),
        }
        .join_pieces(b);
        assert!(whole == cut, "var rows and their copies");
        // a lone worker's run is read as it lies
        ctx.width = 1;
        let (mut lone, mut row) = (make(), fixed(ROWS, 1 << 20, true, true, 0, 3));
        let (a, b) = (
            lone.as_mut_ptr() as *mut SortRun,
            row.as_mut_ptr() as *mut SortRun,
        );
        assert_eq!(
            (
                seal_var_for_merge(&mut ctx, a, tbl.as_ptr()),
                seal_for_merge(&mut ctx, b, 4, spec)
            ),
            (0, 0)
        );
        assert_ordered(a, &|x, y| cmp.cmp(x, y), "a lone worker's var run");
        assert_ordered(b, &|x, y| cmp_rows(2, spec, x, y), "a lone worker's run");
    }
}
