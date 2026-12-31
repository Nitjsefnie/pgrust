use gravity_abi::Ctx;

use super::run;
use crate::Error;

/// # Safety
/// `ctx` is bound.
pub unsafe fn owners(ctx: *mut Ctx, stream: u64) -> i64 {
    run(ctx, |n| {
        let slot = n.stream_of(stream)?;
        Ok(n.spill_table().owners(slot) as i64)
    })
}

/// # Safety
/// `ctx` is bound.
pub unsafe fn part_bytes(ctx: *mut Ctx, stream: u64, part: u32) -> i64 {
    run(ctx, |n| {
        let slot = n.stream_of(stream)?;
        Ok(n.spill_table().stored_bytes(slot, part)? as i64)
    })
}

/// The handle + 1, 0 for no bytes.
/// # Safety
/// `ctx` is bound.
pub unsafe fn open(ctx: *mut Ctx, stream: u64, owner: usize, part: u32) -> i64 {
    run(ctx, |n| {
        let (slot, index) = (n.stream_of(stream)?, n.spill_index);
        if n.spill_table().staged(slot, index) {
            return Err(Error::host(
                "gravity: a kind-7 spill read before its owner's staged bytes were flushed",
            ));
        }
        let Some(r) = n.spill_table().open_stored(slot, owner, part)? else {
            return Ok(0);
        };
        let h = n
            .readers
            .iter()
            .position(Option::is_none)
            .unwrap_or_else(|| {
                n.readers.push(None); // alloc: Exec
                n.readers.len() - 1
            });
        n.readers[h] = Some(r);
        Ok(h as i64 + 1)
    })
}

/// 0 at the end, where the reader goes.
/// # Safety
/// `ctx` is bound.
pub unsafe fn read(ctx: *mut Ctx, handle: usize, buf: &mut [u8]) -> i64 {
    run(ctx, |n| {
        cancelpoll::step("spill v4 read: a reader's chunk").tick()?;
        let Some(Some(r)) = n.readers.get_mut(handle) else {
            let what = format!("gravity: a kind-7 spill read of reader {handle}, not open"); // alloc: Cold
            return Err(Error::host(what));
        };
        let got = r.read(buf)?;
        if got == 0 {
            n.readers[handle] = None;
        }
        Ok(got as i64)
    })
}

/// # Safety
/// `ctx` is bound.
pub unsafe fn close(ctx: *mut Ctx, handle: usize) -> i64 {
    run(ctx, |n| {
        if let Some(r) = n.readers.get_mut(handle) {
            *r = None;
        }
        Ok(0)
    })
}

/// # Safety
/// As `give_inside`.
pub unsafe fn give_range(arg: u64) -> i64 {
    let [at, bytes] = *(arg as *const [u64; 2]);
    give_inside(at as *const u8, 0..bytes as usize);
    0
}

/// # Safety
/// `range` of `d` is dead.
pub unsafe fn give_inside(d: *const u8, range: core::ops::Range<usize>) {
    if pagepool::owns(d) && range.start < range.end {
        crate::mem::region::give_pages_inside(d.add(range.start), range.len());
    }
}
