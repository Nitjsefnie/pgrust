//! Marks an admission on this thread reads.
use super::UNFILED;

/// `f`, an admission no memo files: its reads are not recorded.
pub(crate) fn unfiled<T>(f: impl FnOnce() -> T) -> T {
    UNFILED.with(|c| c.set(c.get() | UNFILED_MARK));
    let _end = MarkEnd(UNFILED_MARK);
    f()
}

struct MarkEnd(u8);

impl Drop for MarkEnd {
    fn drop(&mut self) {
        UNFILED.with(|c| c.set(c.get() & !self.0));
    }
}

pub(super) const UNFILED_MARK: u8 = 1;
pub(super) const IN_GRAPH: u8 = 2;
pub(super) const BY_ROWS: u8 = 4;

pub(crate) fn by_rows<T>(rows: bool, f: impl FnOnce() -> T) -> T {
    UNFILED.with(|c| c.set(c.get() | if rows { BY_ROWS } else { 0 }));
    let _end = MarkEnd(BY_ROWS);
    f()
}

pub(super) struct InGraphEnd(pub(super) u8);

impl Drop for InGraphEnd {
    fn drop(&mut self) {
        UNFILED.with(|c| c.set((c.get() & !IN_GRAPH) | self.0));
    }
}
