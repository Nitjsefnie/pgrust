//! A block of the global allocator inside the pool is pre-faulted without a mapping edge inside its superpage.
#![cfg(all(feature = "global", target_os = "linux"))]

use pagepool::PoolAlloc;

#[global_allocator]
static A: PoolAlloc = PoolAlloc;

#[test]
fn a_prefault_of_a_pool_block_splits_no_mapping() {
    assert!(pagepool::blocks_on_base_pages(), "as the server's pool");
    let mut blocks: Vec<Vec<u64>> = (0..8).map(|_| Vec::with_capacity(11 << 10)).collect();
    for b in &mut blocks {
        let p = core::ptr::NonNull::new(b.as_mut_ptr() as *mut u8).unwrap();
        assert!(
            pagepool::owns(p.as_ptr()) && !pagepool::taken(p.as_ptr()),
            "the global allocator's, in the pool"
        );
        // SAFETY: the vector's own capacity
        unsafe { pagepool::prefault_any(p, b.capacity() * 8) };
    }
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let starts: Vec<usize> = maps
        .lines()
        .filter_map(|l| usize::from_str_radix(l.split('-').next()?, 16).ok())
        .collect();
    for b in &blocks {
        let (lo, hi) = (b.as_ptr() as usize, b.as_ptr() as usize + b.capacity() * 8);
        let edge = starts
            .iter()
            .find(|&&s| s >= lo && s <= hi && s % (2 << 20) != 0);
        assert!(edge.is_none(), "{edge:x?} at {lo:x}..{hi:x}");
    }
}
