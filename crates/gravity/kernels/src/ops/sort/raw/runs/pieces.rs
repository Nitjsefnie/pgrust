use super::super::super::entries::RunShape;
use super::super::super::rowsort::Order;
use super::super::super::runs::{RUN_CUT, RUN_HEAP, RUN_ORDERED};
use super::super::rowsort::permute_in_place;
use crate::host_abi::SEALED;
use gravity_abi::breaker::{SortRun, SORTRUN_HDR, SORTRUN_PIECES};
use gravity_abi::ctx::Ctx;

/// More than a piece, in a total order. A lone worker's run (width 1) has no merge to join it.
pub(super) unsafe fn in_pieces(
    ctx: *const Ctx,
    run: *const SortRun,
    nkey: usize,
    order: Order,
) -> bool {
    let r = &*run;
    (*ctx).width > 1
        && order == Order::Images
        && nkey != 0
        && r.len > r.piece()
        && r.pad[2] & (RUN_ORDERED | RUN_HEAP | RUN_CUT) == 0
}

/// Each piece is ordered under a header of its own, laid over the bytes before it.
pub(super) unsafe fn seal_in_pieces(
    run: *mut SortRun,
    order: &mut dyn FnMut(*mut SortRun) -> i64,
) -> i64 {
    let (len, step) = ((*run).len, (*run).piece());
    for at in (0..len).step_by(step as usize) {
        let p = (*run).row(at as usize).sub(SORTRUN_HDR) as *mut SortRun;
        let pad = [0, 0, (*run).pad[2]];
        let (row_bytes, kind) = ((*run).row_bytes, (*run).kind);
        let under = p.read();
        let cap = step.min(len - at);
        p.write(SortRun {
            cap,
            len: cap,
            row_bytes,
            pad,
            kind,
        });
        let st = order(p);
        p.write(under);
        if st < 0 {
            return st;
        }
    }
    (*run).pad[0] = SEALED;
    (*run).pad[2] |= SORTRUN_PIECES;
    0
}

impl RunShape {
    /// Puts a run sealed in pieces in order whole.
    /// # Safety
    /// `run` is a sealed run of this shape.
    pub unsafe fn join_pieces(&self, run: *mut SortRun) {
        if (*run).pad[2] & SORTRUN_PIECES == 0 {
            return;
        }
        let row = |i: u32| (*run).row(i as usize);
        let mut idx: Vec<u32> = (0..(*run).len).collect(); // alloc: Exec
        idx.sort_by(|&a, &b| self.cmp.cmp(row(a), row(b)));
        permute_in_place(
            core::ptr::null_mut(),
            run,
            &|j| idx[j] as usize,
            self.var,
            &|| false,
        );
        (*run).pad[2] &= !SORTRUN_PIECES;
    }
}
