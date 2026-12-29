#[cfg(target_os = "linux")]
use core::ptr::NonNull;

#[cfg(all(target_os = "linux", not(miri)))]
use {crate::superpage::SUPER, core::ffi::c_void};

#[cfg(target_os = "linux")]
use crate::os;

/// `prefault`, huge outside the pool: advice splits its superpages' mappings.
/// # Safety
/// As `prefault`.
#[cfg(target_os = "linux")]
pub unsafe fn prefault_any(p: NonNull<u8>, len: usize) {
    if !crate::owns(p.as_ptr()) {
        let (page, a) = (os::page_size(), p.as_ptr() as usize);
        let (lo, hi) = (a.next_multiple_of(page), (a + len) & !(page - 1));
        if hi > lo {
            os::advise_huge(lo, hi - lo, true);
        }
    }
    // SAFETY: as above.
    unsafe { crate::prefault(p, len) }
}

/// False: all is at `from`.
/// # Safety
/// The pool's own ranges, `to` PROT_NONE.
#[cfg(all(target_os = "linux", not(miri)))]
pub(crate) unsafe fn move_live(from: usize, to: usize, len: usize) -> bool {
    let flags = libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED | os::MREMAP_DONTUNMAP;
    // SAFETY: as above.
    let moved = unsafe { libc::mremap(from as *mut c_void, len, len, flags, to as *mut c_void) }
        as usize
        == to;
    os::log::note(os::log::Op::Mremap, from, len, flags);
    if !moved {
        // SAFETY: as above.
        unsafe { take_back(from, to, len) };
    }
    moved
}

#[cfg(not(all(target_os = "linux", not(miri))))]
pub(crate) unsafe fn move_live(_from: usize, _to: usize, _len: usize) -> bool {
    false
}

/// Since Linux 6.17 a failed move of several mappings leaves some moved: `to`'s readable head.
#[cfg(all(target_os = "linux", not(miri)))]
unsafe fn take_back(from: usize, to: usize, len: usize) {
    let page = os::page_size();
    let (mut lo, mut hi) = (0, len / page);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if readable(to + mid * page, page) {
            lo = mid + 1
        } else {
            hi = mid
        }
    }
    let (mut at, end) = (0, lo * page);
    while at < end {
        let n = SUPER.min(end - at);
        // SAFETY: readable, and writable.
        unsafe {
            core::ptr::copy_nonoverlapping((to + at) as *const u8, (from + at) as *mut u8, n);
            os::guard(to + at, n);
        }
        at += n;
    }
}

#[cfg(all(target_os = "linux", not(miri)))]
fn readable(at: usize, page: usize) -> bool {
    const MADV_POPULATE_READ: i32 = 22;
    let p = at as *mut c_void;
    loop {
        // SAFETY: only advice.
        if unsafe { libc::madvise(p, page, MADV_POPULATE_READ) } == 0 {
            return true;
        }
        match os::errno() {
            libc::EINTR | libc::EAGAIN => {}
            // SAFETY: one byte; unmapped, or no memory?
            libc::ENOMEM => {
                return unsafe { libc::mincore(p, page, &mut 0u8 as *mut u8 as *mut _) } == 0
            }
            _ => return false,
        }
    }
}

#[cfg(all(test, target_os = "linux", not(miri)))]
mod tests {
    use super::*;

    #[test]
    fn what_a_failed_move_had_moved_comes_back() {
        let (len, page) = (3 * SUPER, os::page_size());
        for moved in [0, page, SUPER, SUPER + 3 * page, len] {
            for unmapped in [false, true] {
                // SAFETY: two mappings of the test's own; `to` as a failed mremap leaves it.
                unsafe {
                    let map = |prot| {
                        libc::mmap(
                            core::ptr::null_mut(),
                            len,
                            prot,
                            libc::MAP_PRIVATE | libc::MAP_ANON,
                            -1,
                            0,
                        ) as usize
                    };
                    let (from, to) = (
                        map(libc::PROT_READ | libc::PROT_WRITE),
                        map(libc::PROT_NONE),
                    );
                    core::ptr::write_bytes((from + moved) as *mut u8, 7, len - moved);
                    if moved > 0 {
                        assert!(os::set_prot(to, moved, true));
                        core::ptr::write_bytes(to as *mut u8, 9, moved);
                    }
                    if unmapped && moved < len {
                        libc::munmap((to + moved) as *mut c_void, len - moved);
                    }
                    take_back(from, to, len);
                    let b = core::slice::from_raw_parts(from as *const u8, len);
                    assert!(
                        b[..moved].iter().all(|&x| x == 9) && b[moved..].iter().all(|&x| x == 7),
                        "{moved} {unmapped}"
                    );
                    libc::munmap(from as *mut c_void, len);
                    libc::munmap(to as *mut c_void, if unmapped { moved } else { len });
                }
            }
        }
    }
}
