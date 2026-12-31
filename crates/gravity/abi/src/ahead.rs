use core::cmp::Ordering;

/// Rows `(at, end)` in their order.
pub type Rows = (*const u8, *const u8);

/// A source read to its end: its next rows, in the same place.
pub type More<'a> = dyn FnMut(usize) -> Option<Rows> + 'a;

#[derive(Clone, Copy)]
pub struct RunsAhead {
    pub stream: u64,
    pub tbl: *const u32,
    pub words: usize,
    pub cmp: unsafe fn(tbl: *const u32, a: *const u8, b: *const u8) -> Ordering,
    /// The sources into one; or false. `more` goes on with one.
    pub merge:
        unsafe fn(tbl: *const u32, sorted: &mut [Rows], out: *mut u8, more: &mut More<'_>) -> bool,
}
