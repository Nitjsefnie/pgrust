//! `Rescue`'s methods: a short road for the page pool's small blocks.
use super::*;
use memledger::door::door_block;
use pagepool::{good_size, is_cache, PoolAlloc};

// The pool serves and its sizes are charged, no block is counted.
static ON: AtomicBool = AtomicBool::new(false);

pub(super) fn settle() {
    let sized = charging_usable() && !USABLE_LAYOUT.load(Ordering::Relaxed).is_null();
    let on = sized && !counting() && !CACHE_TEST.load(Ordering::Acquire).is_null();
    ON.store(on, Ordering::Release);
}

#[inline(always)]
fn small<A: Inner>(a: &A, l: Layout) -> Option<&PoolAlloc> {
    let fits = l.size() <= PoolAlloc::SMALL_MAX && l.align() <= 8 && ON.load(Ordering::Relaxed);
    if fits {
        as_pool(a)
    } else {
        None
    }
}

#[inline(always)]
fn take<A: Inner>(a: &A, l: Layout) -> Option<*mut u8> {
    let pool = small(a, l).filter(|_| memledger::door_cache_depth() == 0)?;
    let (p, took) = pool.small_hit(l.size())?;
    door_block(l.size() as isize, took as isize - l.size() as isize);
    Some(p)
}

// SAFETY: forwarded.
unsafe impl<A: Inner> GlobalAlloc for Rescue<A> {
    #[inline]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // SAFETY: the caller's.
        take(&self.0, l).unwrap_or_else(|| unsafe { self.alloc_any(l) })
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let Some(p) = take(&self.0, l) else {
            // SAFETY: the caller's.
            return unsafe { self.alloc_zeroed_any(l) };
        };
        // SAFETY: a fresh block.
        unsafe { p.write_bytes(0, l.size()) };
        p
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        match small(&self.0, l) {
            Some(pool) if !is_cache(p, l.size(), l.align()) => {
                let had = good_size(l.size(), l.align()) as isize;
                door_block(-(l.size() as isize), l.size() as isize - had);
                // SAFETY: the caller's, the pool serving.
                unsafe { pool.dealloc_served(p, l) }
            }
            // SAFETY: the caller's.
            _ => unsafe { self.dealloc_any(p, l) },
        }
    }

    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        let near = small(&self.0, l).is_some() && new_size <= PoolAlloc::SMALL_MAX;
        if !near || memledger::door_cache_depth() != 0 || is_cache(p, l.size(), l.align()) {
            // SAFETY: the caller's.
            return unsafe { self.realloc_any(p, l, new_size) };
        }
        if good_size(new_size, l.align()) == good_size(l.size(), l.align()) {
            let more = new_size as isize - l.size() as isize;
            door_block(more, -more);
            return p;
        }
        // SAFETY: the caller's size and alignment; then both blocks are live.
        unsafe {
            let np = self.alloc(Layout::from_size_align_unchecked(new_size, l.align()));
            if !np.is_null() {
                np.copy_from_nonoverlapping(p, l.size().min(new_size));
                self.dealloc(p, l);
            }
            np
        }
    }
}
