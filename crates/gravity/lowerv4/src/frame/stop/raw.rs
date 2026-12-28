//! stop.rs's raw half (rule R6): the bytes of a held by-reference value kept in memory of its own, and laid in the region
//! again.
#![allow(unsafe_code)]
use gravity_abi::status::ERROR;
use gravity_abi::{Ctx, PtrWord};
use gravity_driver::mem::spill_host::v4;

use crate::rerun::spool::raw::with_image;

/// A kept value's buffer: its size in bytes, then the value.
const HEAD: usize = 16;
/// The least buffer drawn: a row's text grows in it without a second draw.
const LEAST: usize = 8 << 10;

fn no_room() -> i64 {
    gravity_fn::stash_error(gravity_expr::views::no_space());
    ERROR
}

gravity_abi::host! {
    /// The by-reference datum at `datum` (`typlen` as `spool_keep`'s) copied into the buffer the word at `buf` names, drawn
    /// from the statement's grant and replaced by a wider one when the value outgrows it; its address, or `ERROR` with the
    /// error stashed. The word at `owner` is the ctx that drew it: a worker's words are a copy of the leader's, whose buffer
    /// it neither reads nor gives back.
    /// # Safety — `ctx` is a bound ctx; `buf` and `owner` two of its frame words, zero before the execution's first call;
    /// `datum` a live datum of that length form, outside the buffer.
    pub(super) unsafe fn held_keep(ctx: u64, buf: u64, owner: u64, datum: u64, typlen: i64) -> i64 {
        let (buf, owner) = (buf as usize as *mut u64, owner as usize as *mut u64);
        with_image(ctx, datum, typlen, |x| {
            let old = if *owner == ctx { *buf as usize as *mut u8 } else { core::ptr::null_mut() };
            let cap = if old.is_null() { 0 } else { old.cast::<usize>().read() };
            let at = if x.len() + HEAD <= cap {
                old
            } else {
                let bytes = (x.len() + HEAD).max(2 * cap).max(LEAST).next_multiple_of(8);
                let new = v4::take_unzeroed(ctx as usize as *mut Ctx, bytes);
                if new.is_null() {
                    return no_room();
                }
                if !old.is_null() {
                    v4::give(ctx as usize as *mut Ctx, old);
                }
                new.cast::<usize>().write(bytes);
                (*buf, *owner) = (new as u64, ctx);
                new
            };
            core::ptr::copy_nonoverlapping(x.as_ptr(), at.add(HEAD), x.len());
            at.add(HEAD) as i64
        })
    }

    /// The kept datum at `datum` copied into region `region`: its address, or `ERROR` with the error stashed.
    /// # Safety — `region` is the running function's region slot; `datum` what `held_keep` answered in this execution.
    pub(super) unsafe fn held_back(region: u64, datum: u64, typlen: i64) -> i64 {
        with_image(0, datum, typlen, |x| match (*(region as usize as *mut gravity_fn::Region)).reserve(x.len()) {
            Some(p) => {
                core::ptr::copy_nonoverlapping(x.as_ptr(), p, x.len());
                p as i64
            }
            None => no_room(),
        })
    }
}
