//! How far a lazy span was written.

use super::*;

const LEAST: usize = 4 * SUPER;

/// `s`, about to go warm, its commit lowered to what was written: past that it reads zero.
pub(super) fn lowered(mut s: Span) -> Span {
    if s.committed < LEAST {
        return s;
    }
    let base = s.base.as_ptr() as usize;
    let Some(end) = end_of(base, s.committed) else {
        return s;
    };
    let left = end.next_multiple_of(SUPER).min(s.committed);
    let gone = (s.committed - left) as isize;
    if gone > 0 {
        slot(lazy_slot(base)).committed.store(left as u64, Relaxed);
        stats::in_use(s.tag, -gone);
        stats::LAZY_COMMITTED.fetch_sub(gone, Relaxed);
        stats::claim(-gone);
        s.committed = left;
    }
    s
}

#[cfg(all(target_os = "linux", not(miri)))]
fn end_of(base: usize, len: usize) -> Option<usize> {
    use crate::present::imp::{
        fd, Region, ScanArg, PAGEMAP_SCAN, PAGE_IS_PFNZERO, PAGE_IS_PRESENT, PAGE_IS_SWAPPED,
    };
    const PIECES: usize = 64;
    let fd = fd()?;
    let mut v = [Region {
        start: 0,
        end: 0,
        categories: 0,
    }; PIECES];
    let mut arg = ScanArg {
        size: core::mem::size_of::<ScanArg>() as u64,
        flags: 0,
        start: base as u64,
        end: (base + len) as u64,
        walk_end: 0,
        vec: v.as_mut_ptr() as u64,
        vec_len: PIECES as u64,
        max_pages: 0,
        category_inverted: PAGE_IS_PFNZERO,
        category_mask: PAGE_IS_PFNZERO,
        category_anyof_mask: PAGE_IS_PRESENT | PAGE_IS_SWAPPED,
        return_mask: PAGE_IS_PRESENT,
    };
    // SAFETY: PAGEMAP_SCAN writes at most `vec_len` regions into `v`.
    let n = usize::try_from(unsafe { libc::ioctl(fd, PAGEMAP_SCAN as _, &mut arg) })
        .ok()
        .filter(|&n| n < PIECES)?;
    Some(
        v[..n]
            .iter()
            .map(|r| r.end as usize - base)
            .max()
            .unwrap_or(0),
    )
}

#[cfg(not(all(target_os = "linux", not(miri))))]
fn end_of(_base: usize, _len: usize) -> Option<usize> {
    None
}
