//! A run kept in memory, read where it lies: a row alone where a part is cut, a window of rows as they are merged.
use gravity_abi::ahead::Rows;

use super::super::{Chain, SpillTable};
use crate::mem::fence::Fences;
use crate::mem::runcodec::Lying;
use crate::{Error, Result};

/// The rows of a run a merge holds unpacked: those of a hundred runs lie in a core's own cache.
const WINDOW: usize = 2 << 10;
/// A row's words at most: longer ones do not pack.
const WORDS: usize = 64;

pub(super) struct Lain<'a> {
    chain: &'a Chain,
    run: u32,
    fences: &'a Fences,
    /// A row's bytes.
    rb: usize,
}

/// The rows of a run not merged yet, from row `next` to `end`; `block` begins at row `first`, the one after it at `off`.
pub(super) struct Left<'a> {
    of: Lain<'a>,
    block: Lying<'a>,
    first: u64,
    off: u64,
    next: u64,
    end: u64,
}

fn torn() -> Error {
    Error::host("gravity: spill: a run in memory does not read by its fences")
}

impl<'a> Lain<'a> {
    /// `None` for a run in a file, or whose blocks do not hold whole rows of one length.
    pub(super) fn of(table: &'a SpillTable, slot: u8, run: u32) -> Option<Lain<'a>> {
        let fences = table.run_fences(slot, run).filter(|f| f.plain())?;
        let s = table.stream(slot);
        let (owner, run) = s.run_at(run)?;
        let (chain, rb) = (&s.runs[owner], fences.shape().head as usize);
        let (first, _) = Lying::first_of(chain.held_from(run, 0)?)?;
        let whole = rb <= 8 * WORDS && first.raw.is_multiple_of(rb);
        whole.then_some(Lain {
            chain,
            run,
            fences,
            rb,
        })
    }

    pub(super) fn window(&self) -> usize {
        (WINDOW / self.rb).max(1) * self.rb
    }

    fn block(&self, off: u64) -> Result<(Lying<'a>, u64)> {
        let at = self.chain.held_from(self.run, off);
        let (b, n) = at.and_then(Lying::first_of).ok_or_else(torn)?;
        Ok((b, off + n as u64))
    }

    /// The rows `from..end`, the first of them past fence `i` and at most the next fence.
    pub(super) fn rows(self, i: usize, from: u64, end: u64) -> Result<Left<'a>> {
        let (mut off, mut first) = (0, 0);
        if from > self.fences.row(i) {
            let (at, before) = self.fences.resume(i);
            (off, first) = (at, self.fences.row(i) + 1 - (before / self.rb) as u64);
        }
        loop {
            let (block, next) = self.block(off)?;
            let past = first + (block.raw / self.rb) as u64;
            if from < past {
                return Ok(Left {
                    of: self,
                    block,
                    first,
                    off: next,
                    next: from,
                    end,
                });
            }
            (off, first) = (next, past);
        }
    }

    /// The first row from fence `i` on, at most the next fence's, that is not `before` the cut.
    pub(super) fn place(&self, i: usize, before: impl Fn(&[u8], u64) -> bool) -> Result<u64> {
        let f = self.fences;
        let mut lo = f.row(i);
        if !before(f.rec(i), lo) {
            return Ok(lo);
        }
        lo += 1;
        let end = (f.raw_at(i + 1) / self.rb) as u64;
        if lo == end {
            return Ok(end);
        }
        let (mut off, skip) = f.resume(i);
        let mut first = lo - (skip / self.rb) as u64;
        let mut row = [0u64; WORDS];
        // SAFETY: the words as bytes.
        let row = unsafe { core::slice::from_raw_parts_mut(row.as_mut_ptr() as *mut u8, self.rb) };
        while lo < end {
            let (block, next) = self.block(off)?;
            let past = (first + (block.raw / self.rb) as u64).min(end);
            let mut hi = past;
            while lo < hi {
                let mid = (lo + hi) / 2;
                block.read((mid - first) as usize * self.rb, row)?;
                if before(row, mid) {
                    lo = mid + 1
                } else {
                    hi = mid
                }
            }
            if lo < past {
                break;
            }
            (off, first) = (next, past);
        }
        Ok(lo)
    }
}

impl Left<'_> {
    /// The next rows in `room`, a window; `None` past the last.
    /// # Safety
    /// `room` is a window's room no other rows lie in.
    pub(super) unsafe fn fill(&mut self, room: *mut u8) -> Result<Option<Rows>> {
        if self.next == self.end {
            return Ok(None);
        }
        let rb = self.of.rb;
        let mut past = self.first + (self.block.raw / rb) as u64;
        if self.next == past {
            let (block, off) = self.of.block(self.off)?;
            (self.block, self.first, self.off) = (block, past, off);
            past += (block.raw / rb) as u64;
        }
        let n = (self.end.min(past) - self.next).min((self.of.window() / rb) as u64) as usize;
        let to = core::slice::from_raw_parts_mut(room, n * rb);
        self.block
            .read((self.next - self.first) as usize * rb, to)?;
        self.next += n as u64;
        Ok((n > 0).then(|| (room as *const u8, room.add(n * rb) as *const u8)))
    }
}
