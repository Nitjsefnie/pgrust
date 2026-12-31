//! Many recursions can use up the memory before one of them meets `max_stack_depth`: a deep one asks for it as it goes.

use std::cell::Cell;
use std::sync::atomic::{AtomicPtr, Ordering::Relaxed};

thread_local! {
    static LOOKED: Cell<usize> = const { Cell::new(0) };
    static SHORT_OF_MEMORY: Cell<bool> = const { Cell::new(false) };
}

pub(crate) const LOOK_STEP: usize = 128 * 1024;
const LOOK_FROM: isize = 1024 * 1024;

static MEMORY_PROBE: AtomicPtr<()> = AtomicPtr::new(core::ptr::null_mut());

pub fn set_memory_probe(f: fn() -> bool) {
    MEMORY_PROBE.store(f as *mut (), Relaxed);
}

#[inline(always)]
pub(crate) fn unlooked(stack_depth: isize) -> bool {
    (stack_depth as usize).wrapping_sub(LOOKED.get()) > LOOK_STEP
}

#[cold]
#[inline(never)]
pub(crate) fn past_looked(stack_depth: isize, stack_base_ptr: usize) -> bool {
    if stack_base_ptr == 0 {
        return false;
    }
    if stack_depth > crate::MAX_STACK_DEPTH_BYTES.get() {
        return true;
    }
    let deeper = stack_depth as usize > LOOKED.get();
    // a quarter back: a depth that goes up and down at the edge is not looked at each time
    LOOKED.set((stack_depth as usize).saturating_sub(LOOK_STEP / 4));
    let probe = MEMORY_PROBE.load(Relaxed);
    if !deeper || stack_depth < LOOK_FROM || probe.is_null() {
        return false;
    }
    // SAFETY: only set_memory_probe stores here, always from fn() -> bool.
    let room: fn() -> bool = unsafe { core::mem::transmute(probe) };
    let short = !room();
    SHORT_OF_MEMORY.set(short);
    short
}

pub(crate) fn hint() -> String {
    if SHORT_OF_MEMORY.replace(false) {
        return "The server is short of memory for a deeper recursion.".to_owned();
    }
    format!(
        "Increase the configuration parameter \"max_stack_depth\" (currently {}kB), \
         after ensuring the platform's stack depth limit is adequate.",
        crate::max_stack_depth()
    )
}
