//! reentry.rs `drop_handle`: what the plansources dropped on a recursion's way out hold does not grow with levels x drops.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use gravity_exec::admit::reentry::{self, MAX_DEPTH};
use gravity_exec::Backend;
use gravity_program::Handle;

thread_local! {
    static HELD: Cell<isize> = const { Cell::new(0) };
}

struct Counted;

// SAFETY: every call is the system allocator's; the count is a plain thread-local cell without a destructor.
unsafe impl GlobalAlloc for Counted {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        HELD.with(|h| h.set(h.get() + l.size() as isize));
        // SAFETY: the caller's contract.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HELD.with(|h| h.set(h.get() - l.size() as isize));
        // SAFETY: the caller's contract.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static GLOBAL: Counted = Counted;

fn level(depth: usize) -> Box<Backend> {
    Box::new(Backend::for_level(depth)) // alloc: Cold
}

/// `n` more levels; on the way out each drops a plan of its own, as a plpgsql EXECUTE does with its one-shot plan. The bytes
/// held at the first drop and the most any later one left held.
fn recurse(n: usize, first: &mut Option<isize>, most: &mut isize) {
    reentry::enter(Some(level), None, false, |_, _| {
        if n > 0 {
            recurse(n - 1, first, most);
        }
        first.get_or_insert_with(|| HELD.with(Cell::get));
        reentry::drop_handle(Handle(1 << 40 | n as u64));
        *most = (*most).max(HELD.with(Cell::get));
    })
    .expect("entered")
    .expect("built");
}

#[test]
fn the_drops_of_a_deep_recursion_hold_one_list() {
    const N: usize = 3000;
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(|| {
            let (mut first, mut most) = (None, 0);
            recurse(MAX_DEPTH + N, &mut first, &mut most);
            let grew = most - first.expect("dropped");
            assert!(grew < 1 << 20, "{N} levels dropping a plan each on their way out took {grew} more bytes");
            reentry::teardown();
        })
        .expect("spawn")
        .join()
        .expect("the recursion");
}

/// A running level applies the drops at its next borrow however many a loop under it made, and the list stays bounded.
#[test]
fn a_loop_of_drops_under_a_running_level_stays_bounded() {
    const LOOP: usize = 100_000;
    let (before, most) = reentry::enter(Some(level), None, false, |_, _| {
        let before = HELD.with(Cell::get);
        let mut most = before;
        for i in 0..LOOP {
            reentry::enter(Some(level), None, false, |_, _| ()).expect("entered");
            reentry::drop_handle(Handle(1 << 41 | i as u64));
            most = most.max(HELD.with(Cell::get));
        }
        (before, most)
    })
    .expect("entered")
    .expect("built");
    // the nested level's own state is built inside the loop
    assert!(most - before < 4 << 20, "{} bytes", most - before);
    reentry::enter(Some(level), None, false, |_, _| ()).expect("entered");
    reentry::drop_handle(Handle(1));
    assert_eq!(reentry::drops_listed(), 0, "no level runs: nothing is kept");
    reentry::teardown();
}
