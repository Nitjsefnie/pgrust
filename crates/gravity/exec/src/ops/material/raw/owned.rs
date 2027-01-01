//! An owned spool (`abi::SPOOL_OWNED`).
use core::cell::OnceCell;

use gravity_program::cost::runtime::{
    SEAL_COPY_CHUNK as SEAL_CHUNK, SEAL_COPY_FLOOR as SEAL_FLOOR,
};

use super::*;

#[repr(C)]
pub(crate) struct OwnedObj {
    spools: core::cell::UnsafeCell<abi::OwnedSpools>,
    /// Made by an owner's first record: most runs have one or two of the 256.
    owners: [OnceCell<Box<Owner>>; gravity_abi::breaker::MAX_OWNERS],
    merged: RefCell<Option<Buf>>,
    draw: Draw,
}

/// On its own cache lines: written for each by-reference datum.
#[repr(align(64))]
struct Owner(RefCell<SpoolRt>);

impl OwnedObj {
    pub(crate) fn handle(&self) -> u64 {
        self.spools.get() as u64
    }
}

pub(crate) fn new_owned(rec: u64, draw: Draw) -> PgResult<Box<OwnedObj>> {
    let rec = checked(rec)?;
    let slots = core::array::from_fn(|i| abi::OwnedSlot {
        cell: 0,
        n: 0,
        own: empty(rec, op_owner),
        ordinal: i as u64,
    });
    let spools = core::cell::UnsafeCell::new(abi::OwnedSpools {
        cell: empty(rec, op_merged),
        total: 0,
        pad: [0; 2],
        slots,
    });
    let o = OwnedObj {
        spools,
        owners: [const { OnceCell::new() }; gravity_abi::breaker::MAX_OWNERS],
        merged: RefCell::new(None),
        draw,
    };
    let mut o = Box::new(o); // alloc: Exec
    for s in &mut o.spools.get_mut().slots {
        s.cell = &s.own as *const abi::SpoolCell as u64;
    }
    Ok(o)
}

/// The owners' records in ordinal order; their by-reference datums stay in the owners' copies. `wide` (D4628): one
/// owner's region is lent, several are copied by that many threads, each given back before the next copy.
pub(crate) fn seal(o: &OwnedObj, ctx: *mut Ctx, wide: Option<u16>) -> gravity_driver::Result<()> {
    use gravity_driver::Error;
    // SAFETY: the fill is over: no owner runs
    let sp = unsafe { &mut *o.spools.get() };
    let rec = sp.cell.rec;
    let total: u64 = sp.slots.iter().map(|s| s.n).sum();
    let bytes = total
        .checked_mul(rec)
        .filter(|&n| n <= isize::MAX as u64)
        .ok_or(Error::Host(
            "gravity: nest.spool: an owned spool past the address space".into(),
        ))? as usize;
    for (slot, owner) in sp.slots.iter().zip(o.owners.iter()) {
        if slot.n > 0 && (slot.n > slot.own.cap || slot.own.base == 0 || owner.get().is_none()) {
            return Err(Error::Host(
                "gravity: nest.spool: an owner's count past its spool's records".into(),
            ));
        }
    }
    let held = sp.slots.iter().filter(|s| s.n > 0).count();
    if wide.is_some() && held == 1 {
        let Some(i) = sp.slots.iter().position(|s| s.n > 0) else {
            return Err(Error::Host(
                "gravity: nest.spool: no owner holds the records".into(),
            ));
        };
        let Some(Ok(mut rt)) = o.owners[i].get().map(|w| w.0.try_borrow_mut()) else {
            return Err(Error::Host(
                "gravity: nest.spool: an owned spool sealed inside its own call".into(),
            ));
        };
        let Some(region) = rt.region.take() else {
            return Err(Error::Host(
                "gravity: nest.spool: an owner's records with no region".into(),
            ));
        };
        sp.cell.base = sp.slots[i].own.base;
        sp.cell.cap = total;
        sp.total = total;
        sp.slots[i].n = 0;
        *o.merged.borrow_mut() = Some(region);
        fires::fire("exec.spool.seal"); // D4628: no copy
        return Ok(());
    }
    let oom = |n: usize| {
        let pool = &gravity_driver::POOL;
        Error::OutOfMemory {
            bytes: n as u64,
            held: pool.held(),
            capacity: pool.capacity(),
            why: None,
        }
    };
    let mut merged = match bytes {
        0 => None,
        // SAFETY: the leader's bound ctx
        n => Some(match unsafe { (o.draw)(ctx, n) } {
            Some(r) => Buf::Pool(r),
            None => Buf::File(
                unsafe { gravity_driver::hostimpl::arena::object_map(ctx, n) }?
                    .ok_or_else(|| oom(n))?,
            ),
        }),
    };
    let (mut at, mut pooled) = (0usize, false);
    for (slot, owner) in sp.slots.iter_mut().zip(o.owners.iter()) {
        if slot.n == 0 {
            continue;
        }
        let Some(Ok(mut rt)) = owner.get().map(|w| w.0.try_borrow_mut()) else {
            return Err(Error::Host(
                "gravity: nest.spool: an owned spool sealed inside its own call".into(),
            ));
        };
        let n = (slot.n * rec) as usize;
        if let Some(m) = merged.as_mut() {
            // SAFETY: `n` is at most the owner's `cap` (checked above), `at + n` at most the merged region's `total * rec`
            let (src, dst) = (slot.own.base as *const u8, unsafe {
                m.as_mut_ptr().add(at)
            });
            let wide = match wide {
                Some(width) => unsafe { copy_wide(src, dst, n, width) }?,
                None => false,
            };
            if !wide {
                // SAFETY: as above
                unsafe { core::ptr::copy_nonoverlapping(src, dst, n) };
            }
            pooled |= wide;
        }
        at += n;
        rt.region = None;
        slot.n = 0;
    }
    sp.cell.base = merged.as_mut().map_or(0, |m| m.as_mut_ptr() as u64);
    sp.cell.cap = total;
    sp.total = total;
    *o.merged.borrow_mut() = merged;
    if pooled {
        fires::fire("exec.spool.seal.wide"); // D4628: the pool copied
    }
    Ok(())
}

/// The pages are first touched on many threads. `Ok(false)`: not run, the caller copies.
/// # Safety
/// `len` readable bytes at `src` and writable ones at `dst`, disjoint, that nothing else writes.
unsafe fn copy_wide(
    src: *const u8,
    dst: *mut u8,
    len: usize,
    width: u16,
) -> gravity_driver::Result<bool> {
    let chunks = len.div_ceil(SEAL_CHUNK);
    let Some(pool) =
        gravity_parallel::installed_pool().filter(|_| width >= 2 && chunks >= SEAL_FLOOR)
    else {
        return Ok(false);
    };
    let (src, dst) = (src as usize, dst as usize);
    let job = |_: u16, claim: gravity_abi::MorselRange| -> gravity_driver::Result<()> {
        for k in claim.lo as usize..(claim.hi as usize).min(chunks) {
            let (lo, hi) = (k * SEAL_CHUNK, ((k + 1) * SEAL_CHUNK).min(len));
            // SAFETY: within both ranges; every byte is in one chunk, every chunk in one claim
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (src + lo) as *const u8,
                    (dst + lo) as *mut u8,
                    hi - lo,
                )
            };
        }
        Ok(())
    };
    pool.run(
        width,
        &gravity_parallel::PartitionRange::new(chunks as u64, 1),
        &job,
    )
    .map_err(|f| f.error)?;
    Ok(true)
}

/// The record count, after the fill, of the spool with the handle word `h`.
pub(crate) fn sealed_total(h: u64) -> u64 {
    // SAFETY: a live `OwnedObj`'s handle
    unsafe { (*(h as *const abi::OwnedSpools)).total }
}

unsafe fn op_merged(_h: *mut abi::Head, _ctx: *mut Ctx, _code: u64, _a: u64, _b: u64) -> i64 {
    fail("nest.spool: an owned spool's merged cell appended to (each owner fills its own spool)")
}

unsafe fn op_owner(h: *mut abi::Head, ctx: *mut Ctx, code: u64, a: u64, b: u64) -> i64 {
    // SAFETY: `h` is `own` of a slot of a live `OwnedObj` (only `new_owned` names this runtime), whose first field the
    // slots are, by ordinal. Only this owner touches its slot and its `owners` cell during the fill.
    let slot = h
        .cast::<u8>()
        .sub(core::mem::offset_of!(abi::OwnedSlot, own))
        .cast::<abi::OwnedSlot>();
    let i = (*slot).ordinal as usize;
    let obj = slot
        .cast::<u8>()
        .sub(abi::OWNED_SLOTS + i * abi::OWNED_SLOT_BYTES)
        .cast::<OwnedObj>();
    let draw = (*obj).draw;
    let cell = &(*obj).owners[i];
    let owner = cell.get_or_init(|| Box::new(Owner(SpoolRt::new(draw)))); // alloc: Exec
    run(&owner.0, &mut (*slot).own, ctx, code, a, b)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{append_at, datum, pool};
    use super::*;

    #[test]
    fn a_wide_seal_lends_one_owners_region_and_keeps_the_ordinal_order() {
        let cases: [(&[u64], Option<u16>); 5] = [
            (&[0, 300, 0], Some(8)),
            (&[300], Some(1)),
            (&[5, 0, 200, 1], Some(8)),
            (&[5, 0, 200, 1], None),
            (&[300], None),
        ];
        for (counts, wide) in cases {
            let o = new_owned(16, pool).expect("an owned spool");
            let mut want = Vec::new(); // alloc: Cold
            for (i, &n) in counts.iter().enumerate() {
                let slot = unsafe { &raw mut (*o.spools.get()).slots[i] };
                for k in 0..n {
                    unsafe { append_at((*slot).cell, k, &datum(i as u64 * 1000 + k)) };
                }
                unsafe { (*slot).n = n };
                want.extend((0..n).map(|k| datum(i as u64 * 1000 + k)));
            }
            let held: Vec<usize> = (0..counts.len()).filter(|&i| counts[i] > 0).collect(); // alloc: Cold
            assert!(
                (0..o.owners.len()).all(|i| o.owners[i].get().is_some() == held.contains(&i)),
                "{counts:?} {wide:?}: an owner's state is made by its first record"
            );
            let base = |i: usize| unsafe { (*o.spools.get()).slots[i].own.base };
            let lent = (wide.is_some() && held.len() == 1).then(|| base(held[0]));
            seal(&o, core::ptr::null_mut(), wide)
                .unwrap_or_else(|e| panic!("{counts:?} {wide:?}: {e:?}"));
            let sp = unsafe { &*o.spools.get() };
            assert_eq!(
                (sp.total, sp.cell.cap),
                (want.len() as u64, want.len() as u64),
                "{counts:?} {wide:?}: the sealed count"
            );
            assert!(
                sp.slots.iter().all(|s| s.n == 0),
                "{counts:?} {wide:?}: every owner's count taken"
            );
            match lent {
                Some(b) => assert_eq!(
                    sp.cell.base, b,
                    "{counts:?} {wide:?}: the one owner's region lent, no copy"
                ),
                None => assert!(
                    sp.slots.iter().all(|s| s.own.base != sp.cell.base),
                    "{counts:?} {wide:?}: a merged region of its own"
                ),
            }
            for (k, w) in want.iter().enumerate() {
                let rec = unsafe { (sp.cell.base as *const u64).add(k * 2) };
                let got = unsafe {
                    std::slice::from_raw_parts(rec.read() as *const u8, rec.add(1).read() as usize)
                };
                assert_eq!(
                    got,
                    &w[..],
                    "{counts:?} {wide:?}: record {k} in owner ordinal order"
                );
            }
        }
    }
}
