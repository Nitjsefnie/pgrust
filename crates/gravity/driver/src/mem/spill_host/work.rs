use core::ops::Range;

use gravity_abi::status::OK;
use gravity_abi::Ctx;

use super::{own_reused, v4};
use crate::hostimpl::inner_of;

/// The key of a free block that goes when the keeping ends.
pub(super) const KEPT: usize = gravity_abi::program::WORK_KEEP as usize;

/// # Safety
/// `ctx` is a bound ctx.
pub(super) unsafe fn work_take(ctx: *mut Ctx, bytes: usize) -> i64 {
    if !mempolicy::grow::work_from_grant(bytes as u64) {
        return 1;
    }
    let n = inner_of(ctx);
    let free = n.bigs.iter_mut().filter(|b| b.0 == 0 && b.2 >= bytes);
    if let Some(b) = free.min_by_key(|b| b.2) {
        b.0 = b.1;
        let p = b.1;
        own_reused(n, p);
        return p as i64;
    }
    let want = bytes.next_multiple_of(8);
    let p = v4::take_unzeroed(ctx, want);
    if p.is_null() {
        return 0;
    }
    inner_of(ctx).bigs.push((p as usize, p as usize, want)); // alloc: Exec
    p as i64
}

/// A mapped file stays to the statement's end: mapping one a run costs its page faults each time.
/// # Safety
/// Nothing reads the block at `p` after.
pub(super) unsafe fn work_give(ctx: *mut Ctx, p: usize) -> i64 {
    let n = inner_of(ctx);
    if p <= KEPT {
        n.work_keep = p == KEPT;
        if !n.work_keep {
            give_kept(ctx, 0..usize::MAX);
        }
        return OK;
    }
    let Some(i) = n.bigs.iter().position(|b| b.1 == p) else {
        return OK;
    };
    if n.owner_maps.iter().any(|m| m.as_mut_ptr() as usize == p) {
        n.bigs[i].0 = 0;
    } else if n.work_keep {
        n.bigs[i].0 = KEPT;
    } else {
        n.bigs.swap_remove(i);
        v4::give(ctx, p as *mut u8);
    }
    OK
}

pub(super) unsafe fn give_kept(ctx: *mut Ctx, sizes: Range<usize>) {
    let kept = |b: &(usize, usize, usize)| b.0 == KEPT && sizes.contains(&b.2);
    while let Some(i) = inner_of(ctx).bigs.iter().position(kept) {
        let p = inner_of(ctx).bigs.swap_remove(i).1;
        v4::give(ctx, p as *mut u8);
    }
}
