use super::*;
use crate::host_abi::{sort_next, SORT_MODE_ONCE};
use crate::ops::sort::raw::behind::ROWS as STEP;
use core::cell::Cell;
use gravity_abi::program::{ProgramBlock, SPILL_PAGES_GIVE};

thread_local!(static GIVEN: Cell<usize> = const { Cell::new(0) });

/// What is given back is gone at once.
unsafe extern "C" fn host(_: *mut Ctx, op: u32, arg: u64) -> i64 {
    assert_eq!(op, SPILL_PAGES_GIVE);
    let [at, bytes] = *(arg as *const [u64; 2]);
    core::ptr::write_bytes(at as *mut u8, 0xA5, bytes as usize);
    GIVEN.set(GIVEN.get() + bytes as usize);
    0
}

#[test]
fn a_run_read_once_gives_its_passed_rows_and_their_copies() {
    const ROWS: usize = 30_000;
    let tbl = var_tbl(false, false);
    let mut from = var_run(ROWS, false, false, false, 0, 3);
    let mut arena = vec![0u64; 1 << 20]; // alloc: Cold
    let mut ctx = arena_ctx(&mut arena);
    // SAFETY: `to` holds the header, the rows and the copies of `from`'s run.
    unsafe {
        let a = from.as_mut_ptr() as *mut SortRun;
        assert_eq!(seal_var(&mut ctx, a, tbl.as_ptr()), 0);
        let (rb, var) = (VAR as usize, var_shape(tbl.as_ptr()));
        let cmp = RowCmp::of(tbl.as_ptr());
        let shape = RunShape { cmp, rb, var };
        let copies = shape.var_len((*a).row(0), ROWS as u32) as usize;
        let text = |row: *const u8| {
            let slot = row.add(32) as *const [u32; 2];
            let [size, off] = slot.read_unaligned();
            let copy = (slot as *const u8).add(off as usize);
            core::slice::from_raw_parts(copy, size as usize).to_vec() // alloc: Cold
        };
        let mut program = Box::new(ProgramBlock::NONE); // alloc: Cold
        program.spill = Some(host);
        ctx.program = &mut *program;
        for ordered in [true, false] {
            let mut to = vec![0u64; from.len()]; // alloc: Cold
            let b = to.as_mut_ptr() as *mut SortRun;
            b.write(a.read());
            (*b).pad[2] = if ordered { SORTRUN_COPIES_IN_ORDER } else { 0 };
            let (rows, end) = ((*b).row(0) as *mut u8, (*b).row(ROWS) as *mut u8);
            assert!(shape.merge(&mut [((*a).row(0) as usize, ROWS as u32)], rows, end));
            let mut own = gravity_abi::Partials::two(b as *mut u8, [core::ptr::null_mut(); 2]);
            program.partial = &mut own;
            GIVEN.set(0);
            for i in 0..ROWS {
                let row = sort_next(&mut ctx, tbl.as_ptr(), SORT_MODE_ONCE as u64, i as u64);
                assert_eq!(row, (*b).row(i));
                for j in [i.saturating_sub(STEP as usize), i] {
                    assert_eq!(tag(b, j), tag(a, j), "row {j} at row {i}");
                    assert_eq!(text((*b).row(j)), text((*a).row(j)), "row {j} at row {i}");
                }
            }
            let steps = ROWS / STEP as usize - 1;
            let passed = steps * STEP as usize;
            let gone = shape.var_len((*a).row(0), passed as u32) as usize;
            assert!(gone < copies);
            assert_eq!(GIVEN.get(), passed * rb + if ordered { gone } else { 0 });
        }
    }
}
