//! An error the adapter holds behind the rows it completed keeps the host's own error (its SQLSTATE and text) until the
//! fetch that raises it, though the thread's stash is emptied in between (exec `run_at`'s end). An interrupt (a cancel, a
//! timeout, a termination) is never held: the fetch it lands in raises it. One test: it registers the process-wide hooks.

use gravity_driver_rig as common;

use std::cell::RefCell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use common::*;
use gravity_abi::Datum;
use gravity_driver::{Entry, HeldHooks, PullAdapter, HELD_HOOKS, HELD_INTERRUPT};

thread_local! {
    static STASH: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn take() -> Option<Box<dyn std::any::Any + Send + Sync>> {
    STASH.take().map(|e| Box::new(e) as Box<dyn std::any::Any + Send + Sync>)
}

fn restash(p: &(dyn std::any::Any + Send + Sync)) {
    STASH.set(p.downcast_ref::<String>().cloned());
}

#[test]
fn an_error_held_behind_rows_keeps_the_hosts_own_error_for_the_next_fetch() {
    assert!(HELD_HOOKS.set(HeldHooks { take, restash }).is_ok());
    assert!(HELD_INTERRUPT.set(|| STASH.with_borrow(|e| e.as_deref() == Some("canceling statement"))).is_ok());
    let mut entry = Entry::new(4);
    let table = RangeTable::new(8, 4);
    table.fail_block.store(2, Ordering::Relaxed);
    let (flag, nulls, params): (_, [u8; 4], [Datum; 4]) = (AtomicU8::new(0), [0; 4], [100, 0, 0, 0]);
    let program = Arc::new(p_two_arms(16));
    let mut adapter = PullAdapter::new(2, 16);
    for taken in [false, true] {
        let mut derive = FakeDerive::ranges(table.clone());
        adapter.open(&mut entry, None, &program, &mut derive, parts(&params, &nulls, &flag), lease(gravity_driver::Grant::of(8 << 20))).unwrap();
        STASH.set(Some("invalid input syntax".to_string()));
        assert_eq!(adapter.fetch(&mut entry, 3, &mut |_, _| Ok(())), Ok(3), "the rows before the error come first");
        assert_eq!(STASH.take(), None, "the error is held with its host's, nothing left to a stash that ends here");
        if taken {
            assert!(adapter.take_failed().is_some());
        } else {
            assert_eq!(adapter.fetch(&mut entry, 5, &mut |_, _| Ok(())), Ok(5), "the rest of the rows");
            assert!(adapter.fetch(&mut entry, 1, &mut |_, _| Ok(())).is_err());
        }
        assert_eq!(STASH.take().as_deref(), Some("invalid input syntax"), "the host's error is back for the raise");
        adapter.close(&mut entry, false);
    }
    let mut derive = FakeDerive::ranges(table);
    adapter.open(&mut entry, None, &program, &mut derive, parts(&params, &nulls, &flag), lease(gravity_driver::Grant::of(8 << 20))).unwrap();
    STASH.set(Some("canceling statement".to_string()));
    assert!(adapter.fetch(&mut entry, 3, &mut |_, _| Ok(())).is_err(), "a cancel is raised where it lands");
    assert_eq!(STASH.take().as_deref(), Some("canceling statement"));
    adapter.close(&mut entry, false);
}
