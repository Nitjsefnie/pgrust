//! How a run's blocks are coded, and where they lie.
use super::{packed, RowShape, BLOCK, HDR, PACKED, STORED};
use crate::{Error, Result};

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Coding {
    #[default]
    Raw,
    Lz4,
    /// Fixed rows of so many words.
    Packed(usize),
}

impl Coding {
    /// The raw bytes of each block but a run's last: packed ones hold whole rows.
    pub(super) fn block(self) -> usize {
        match self {
            Coding::Packed(words) if words <= packed::COLS => BLOCK - BLOCK % (8 * words),
            _ => BLOCK,
        }
    }
}

/// A run's blocks in a file that compresses it, or not: then a fixed row's are packed.
pub(super) fn coding(compress: bool, shape: Option<&RowShape>) -> Coding {
    match shape {
        _ if compress => Coding::Lz4,
        Some(RowShape {
            head, var: None, ..
        }) => Coding::Packed(*head as usize / 8),
        _ => Coding::Raw,
    }
}

/// A put run's coded blocks: each one's part offset, the raw bytes of all but the last, the part's bytes.
pub(crate) struct Blocks<'a> {
    pub(crate) starts: &'a [u64],
    pub(crate) raw: usize,
    pub(crate) total: u64,
}

/// A coded block read where it lies.
#[derive(Clone, Copy)]
pub(crate) struct Lying<'a> {
    /// Its raw bytes.
    pub(crate) raw: usize,
    kind: u32,
    enc: &'a [u8],
}

impl<'a> Lying<'a> {
    /// The block `bytes` begin with, and its bytes there; `None` for one that reads only whole.
    pub(crate) fn first_of(bytes: &'a [u8]) -> Option<(Lying<'a>, usize)> {
        let word = |at: usize| {
            bytes
                .get(at..at + 4)?
                .try_into()
                .ok()
                .map(u32::from_le_bytes)
        };
        let (head, len) = (word(0)?, word(4)? as usize);
        let (kind, raw) = (head & !(PACKED - 1), (head & (PACKED - 1)) as usize);
        let enc = bytes.get(HDR..HDR + len)?;
        let reads = match kind {
            PACKED => true,
            STORED => raw == len,
            _ => false,
        };
        reads.then_some((Lying { raw, kind, enc }, HDR + len))
    }

    /// Its raw bytes from `from` on, whole rows, into `dst`.
    pub(crate) fn read(&self, from: usize, dst: &mut [u8]) -> Result<()> {
        if self.kind == PACKED {
            return packed::unpack_at(self.enc, self.raw, from, dst);
        }
        let rows = self.enc.get(from..from + dst.len());
        dst.copy_from_slice(rows.ok_or_else(|| Error::host("gravity: spill: rows past a block"))?);
        Ok(())
    }
}
