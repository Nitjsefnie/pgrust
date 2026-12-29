use super::super::super::entries::RunShape;
use super::super::super::rowsort::{var_alloc, Order, VarShape};
use super::super::super::runs::{RUN_CUT, RUN_HEAP, RUN_ORDERED};
use super::super::rowsort::permute_in_place;
use super::SortCopy;
use crate::host_abi::SEALED;
use gravity_abi::breaker::{SortRun, SORTRUN_COPIES_IN_ORDER, SORTRUN_HDR, SORTRUN_PIECES};
use gravity_abi::ctx::Ctx;
use gravity_abi::program::{work_give, work_keep, work_try};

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

/// The pieces take their scratch blocks one after the other from the same memory.
pub(super) unsafe fn seal_in_pieces(
    ctx: *mut Ctx,
    run: *mut SortRun,
    var: Option<VarShape>,
    order: &mut dyn FnMut(*mut SortRun) -> i64,
) -> i64 {
    work_keep(ctx, true);
    let st = seal_each(ctx, run, var, order);
    work_keep(ctx, false);
    st
}

/// Each piece is ordered under a header of its own, laid over the bytes before it.
unsafe fn seal_each(
    ctx: *mut Ctx,
    run: *mut SortRun,
    var: Option<VarShape>,
    order: &mut dyn FnMut(*mut SortRun) -> i64,
) -> i64 {
    let (len, step) = ((*run).len, (*run).piece());
    let mut laid = true;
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
        laid = st >= 0 && laid && var.is_some_and(|v| lay_copies(ctx, p, v));
        p.write(under);
        if st < 0 {
            return st;
        }
    }
    (*run).pad[0] = SEALED;
    (*run).pad[2] |= SORTRUN_PIECES | if laid { SORTRUN_COPIES_IN_ORDER } else { 0 };
    0
}

/// `f` over the slots of `n` rows of `rb` bytes from `row` that have a copy, with the copy's bytes, in order.
unsafe fn copies(
    row: *const u8,
    n: usize,
    rb: usize,
    var: VarShape,
    f: &mut dyn FnMut(*mut u8, usize),
) {
    for i in 0..n {
        for c in 0..var.nvar {
            let slot = row.add(i * rb + *var.slots.add(2 * c + 1) as usize) as *mut u8;
            let size = (slot as *const u32).read_unaligned();
            if size != 0 {
                f(slot, var_alloc(size) as usize);
            }
        }
    }
}

unsafe fn copy_of(slot: *const u8) -> *mut u8 {
    slot.add((slot.add(4) as *const u32).read_unaligned() as usize) as *mut u8
}

/// The ordered piece's copies laid in its rows' order: those of a range of rows are one block. False: not moved.
unsafe fn lay_copies(ctx: *mut Ctx, piece: *mut SortRun, var: VarShape) -> bool {
    let (row, n, rb) = (
        (*piece).row(0),
        (*piece).len as usize,
        (*piece).row_bytes as usize,
    );
    let (mut lo, mut hi, mut bytes) = (usize::MAX, 0, 0);
    copies(row, n, rb, var, &mut |slot, len| {
        let at = copy_of(slot) as usize;
        (lo, hi, bytes) = (lo.min(at), hi.max(at + len), bytes + len);
    });
    if bytes == 0 || hi - lo != bytes {
        return bytes == 0;
    }
    let lay = |tmp: *mut u8| {
        let mut o = 0;
        copies(row, n, rb, var, &mut |slot, len| {
            core::ptr::copy_nonoverlapping(copy_of(slot), tmp.add(o), len);
            (slot.add(4) as *mut u32).write_unaligned((lo + o - slot as usize) as u32);
            o += len;
        });
        core::ptr::copy_nonoverlapping(tmp, lo as *mut u8, bytes);
    };
    match if ctx.is_null() {
        None
    } else {
        work_try(ctx, bytes as u64)
    } {
        None => lay(SortCopy::allocator(ctx, bytes).as_mut_ptr()),
        Some(p) if p.is_null() => return false,
        Some(p) => {
            lay(p);
            work_give(ctx, p);
        }
    }
    true
}

impl RunShape {
    /// Where the copies of `n` rows from `row` on start in a piece whose copies lie in its rows' order.
    /// # Safety
    /// The rows are live rows of this shape.
    pub unsafe fn first_copy(&self, row: *const u8, n: u32) -> Option<*const u8> {
        let var = self.var?;
        let slot = |i: usize| {
            row.add(i / var.nvar * self.rb + *var.slots.add(2 * (i % var.nvar) + 1) as usize)
        };
        let held = |s: &*const u8| (*s as *const u32).read_unaligned() != 0;
        (0..n as usize * var.nvar)
            .map(slot)
            .find(held)
            .map(|s| copy_of(s) as *const u8)
    }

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
        (*run).pad[2] &= !(SORTRUN_PIECES | SORTRUN_COPIES_IN_ORDER);
    }
}
