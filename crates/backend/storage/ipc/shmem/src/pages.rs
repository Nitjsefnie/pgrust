//! The memory shared structures lie on.

use std::alloc::Layout;

#[cfg(all(unix, not(miri)))]
use pgsync::Mutex;

// Every request lies on pages that are backed as they are touched, like the segment's: many structures are sized for the
// most backends and hold a few, and the allocator would write the zeros of all of it. From this size on a request gets
// a mapping of its own; the smaller ones (a shared hash table's segments, 2 KiB each) follow one another in chunks.
#[cfg(all(unix, not(miri)))]
const OWN_PAGES_MIN: usize = 32 << 10;
#[cfg(all(unix, not(miri)))]
const CHUNK: usize = 1 << 20;
/// The rest of the last chunk: where it begins and ends.
#[cfg(all(unix, not(miri)))]
static SMALL: Mutex<(usize, usize)> = Mutex::new((0, 0));

#[cfg(all(unix, not(miri)))]
fn zero_pages(size: usize) -> *mut u8 {
    // SAFETY: a new private anonymous mapping, page-aligned and zeroed.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return std::ptr::null_mut();
    }
    // a few touched entries would hold 2 MiB each on a THP=always host
    #[cfg(target_os = "linux")]
    // SAFETY: advice only, over the mapping just made.
    unsafe {
        libc::madvise(p, size, libc::MADV_NOHUGEPAGE)
    };
    p.cast()
}

#[cfg(all(unix, not(miri)))]
pub(super) fn zeroed(layout: Layout) -> *mut u8 {
    let size = layout.size();
    if size >= OWN_PAGES_MIN {
        return zero_pages(size);
    }
    let mut rest = SMALL.lock().unwrap_or_else(|e| e.into_inner());
    if rest.1 - rest.0 < size {
        let chunk = zero_pages(CHUNK);
        if chunk.is_null() {
            return chunk;
        }
        let at = chunk.expose_provenance();
        *rest = (at, at + CHUNK);
    }
    let at = rest.0;
    rest.0 += size;
    std::ptr::with_exposed_provenance_mut(at)
}

#[cfg(not(all(unix, not(miri))))]
pub(super) fn zeroed(layout: Layout) -> *mut u8 {
    // SAFETY: the caller's layout has non-zero size.
    unsafe { std::alloc::alloc_zeroed(layout) }
}
