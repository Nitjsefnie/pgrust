//! A call's evaluation scratch and values' context, kept for the next call of the same statement.
use core::cell::Cell;
use core::mem::ManuallyDrop;
use std::thread::LocalKey;

use memledger::charge::{context, Owner};

use super::Ctx;

type Spare = Cell<Option<(Owner, Ctx)>>;

thread_local! {
    static SPARE: Spare = const { Cell::new(None) };
    static VALUES: Spare = const { Cell::new(None) };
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

pub(super) fn release() {
    SPARE.take();
    VALUES.take();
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
}
