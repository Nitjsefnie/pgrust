//! The memory of the rows a run's one reader has passed.
use super::super::entries::RunShape;
use super::rowsort::{var_shape, RowCmp};
use crate::util::spill;
use gravity_abi::breaker::{SortRun, SORTRUN_COPIES_IN_ORDER, SORTRUN_PIECES};
use gravity_abi::ctx::Ctx;
use gravity_abi::program::SPILL_PAGES_GIVE;

/// As many stay behind the reader.
pub(super) const ROWS: u64 = 4096;

/// # Safety
/// `run` is sealed under `tbl`; nobody reads its rows before `i` again.
#[cold]
pub(super) unsafe fn give(ctx: *mut Ctx, run: &SortRun, tbl: *const u32, i: u64) {
    if i < 2 * ROWS {
        return;
    }
    let (from, to) = ((i - 2 * ROWS) as usize, (i - ROWS) as usize);
    let back = |at: *const u8, end: *const u8| {
        let w = [at as u64, end as u64 - at as u64];
        spill(ctx, SPILL_PAGES_GIVE, w.as_ptr() as i64);
    };
    let ordered =
        run.pad[2] & (SORTRUN_COPIES_IN_ORDER | SORTRUN_PIECES) == SORTRUN_COPIES_IN_ORDER;
    if let Some(var) = var_shape(tbl).filter(|_| ordered) {
        let shape = RunShape {
            cmp: RowCmp::of(tbl),
            rb: run.row_bytes as usize,
            var: Some(var),
        };
        let first = |row: usize| shape.first_copy(run.row(row), run.len - row as u32);
        if let (Some(at), Some(end)) = (first(from), first(to)) {
            back(at, end);
        }
    }
    back(run.row(from), run.row(to));
}
