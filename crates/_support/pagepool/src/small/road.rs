use super::*;

impl crate::PoolAlloc {
    pub const SMALL_MAX: usize = SMALL_MAX;

    /// A block aligned to 8, and its size.
    #[inline(always)]
    pub fn small_hit(&self, size: usize) -> Option<(*mut u8, usize)> {
        let h = heap();
        let r = h.cur[class_of(size, 8)].get();
        // SAFETY: as `alloc`.
        unsafe {
            if (*r).free == 0 {
                return None;
            }
            let took = (*r).size as usize;
            count(h, took as isize);
            Some((pop(r), took))
        }
    }
}
