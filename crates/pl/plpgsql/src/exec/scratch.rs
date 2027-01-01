//! A call's evaluation scratch, values' context and variables' array, kept for the next call of the same statement.
use core::cell::Cell;
use core::mem::ManuallyDrop;
use std::thread::LocalKey;

use memledger::charge::{context, Owner};

use super::{Ctx, DatumVal};

type Spare = Cell<Option<(Owner, Ctx)>>;

thread_local! {
    static SPARE: Spare = const { Cell::new(None) };
    static VALUES: Spare = const { Cell::new(None) };
    static DATUMS: Cell<Option<(Owner, Vec<DatumVal>)>> = const { Cell::new(None) };
}

pub(super) struct Scratch {
    ctx: ManuallyDrop<Ctx>,
    // The ledger's owner it was made under: another statement makes its own.
    owner: Owner,
    home: &'static LocalKey<Spare>,
}

impl Scratch {
    pub fn take() -> Scratch {
        Scratch::from(&SPARE, || Ctx::new("PLpgSQL eval scratch"))
    }

    /// Made at its first use: a call whose variables are all by-value needs none.
    pub fn values() -> Scratch {
        Scratch::from(&VALUES, || Ctx::lazy_aset("PLpgSQL per-invocation values"))
    }

    fn from(home: &'static LocalKey<Spare>, make: fn() -> Ctx) -> Scratch {
        let owner = context().0;
        let ctx = match home.take() {
            Some((o, ctx)) if o == owner => ctx,
            _ => make(),
        };
        Scratch {
            ctx: ManuallyDrop::new(ctx),
            owner,
            home,
        }
    }
}

impl core::ops::Deref for Scratch {
    type Target = Ctx;
    #[inline]
    fn deref(&self) -> &Ctx {
        &self.ctx
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // SAFETY: taken once, here.
        let ctx = unsafe { ManuallyDrop::take(&mut self.ctx) };
        ctx.reset();
        let _ = self.home.try_with(|s| s.set(Some((self.owner, ctx))));
    }
}

/// The variables of one call, emptied at its end.
pub struct Datums {
    vals: Vec<DatumVal>,
    owner: Owner,
}

impl Datums {
    pub(super) fn of(n: usize) -> types_error::PgResult<Datums> {
        let owner = context().0;
        let mut vals = match DATUMS.take() {
            Some((o, v)) if o == owner => v,
            _ => Vec::new(),
        };
        if vals.capacity() < n {
            vals = ::mcx::std_vec_with_capacity("plpgsql", n)?;
        }
        Ok(Datums { vals, owner })
    }

    #[inline]
    pub(super) fn push(&mut self, v: DatumVal) {
        self.vals.push(v);
    }
}

impl core::ops::Deref for Datums {
    type Target = [DatumVal];
    #[inline]
    fn deref(&self) -> &[DatumVal] {
        &self.vals
    }
}

impl core::ops::DerefMut for Datums {
    #[inline]
    fn deref_mut(&mut self) -> &mut [DatumVal] {
        &mut self.vals
    }
}

impl Drop for Datums {
    fn drop(&mut self) {
        let mut vals = core::mem::take(&mut self.vals);
        vals.clear();
        let _ = DATUMS.try_with(|s| s.set(Some((self.owner, vals))));
    }
}

pub(super) fn release() {
    SPARE.take();
    VALUES.take();
    DATUMS.take();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_scratch_serves_the_next_call_empty() {
        release();
        let first = Scratch::take();
        let at = core::ptr::from_ref(first.mcx().context());
        let nested = Scratch::take();
        assert_ne!(
            at,
            core::ptr::from_ref(nested.mcx().context()),
            "a nested call has its own"
        );
        drop(nested);
        core::mem::forget(mcx::slice_in(first.mcx(), &[1u8; 100]).unwrap());
        assert!(first.mcx().context().used() > 0);
        drop(first);
        // takes the place a freed one would leave
        let _other = Ctx::new("PLpgSQL eval scratch");
        let again = Scratch::take();
        assert_eq!(at, core::ptr::from_ref(again.mcx().context()));
        assert_eq!(again.mcx().context().used(), 0);
    }
    #[test]
    fn a_calls_variables_leave_their_room_to_the_next() {
        release();
        let mut first = Datums::of(3).unwrap();
        (0..3).for_each(|_| first.push(DatumVal::Rec(None)));
        let at = first.as_ptr();
        let nested = Datums::of(3).unwrap();
        assert_ne!(at, nested.as_ptr(), "a nested call has its own");
        drop(nested);
        drop(first);
        let again = Datums::of(2).unwrap();
        assert_eq!((again.as_ptr(), again.len()), (at, 0));
        drop(again);
        assert!(Datums::of(9).unwrap().vals.capacity() >= 9);
    }
}
