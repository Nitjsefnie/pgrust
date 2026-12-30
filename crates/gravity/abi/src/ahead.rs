use core::cmp::Ordering;

#[derive(Clone, Copy)]
pub struct RunsAhead {
    pub stream: u64,
    pub tbl: *const u32,
    pub words: usize,
    pub cmp: unsafe fn(tbl: *const u32, a: *const u8, b: *const u8) -> Ordering,
    /// Ranges `(at, end)` into one; or false.
    pub merge:
        unsafe fn(tbl: *const u32, sorted: &mut [(*const u8, *const u8)], out: *mut u8) -> bool,
}
