//! How a run's blocks are coded, and where they lie.
use super::{packed, RowShape, BLOCK};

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
