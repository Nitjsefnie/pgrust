//! `Rescue`'s methods without a page pool.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;

pub(super) fn settle() {}

// SAFETY: forwarded.
unsafe impl<A: Inner> GlobalAlloc for Rescue<A> {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        self.alloc_any(l)
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        self.alloc_zeroed_any(l)
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        self.dealloc_any(p, l)
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        self.realloc_any(p, l, new_size)
    }
}
