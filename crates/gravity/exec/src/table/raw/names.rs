#![allow(unsafe_code)]
use gravity_abi::breaker::{Rec, MINCODE_NONE};
use gravity_kernels::table::names::{named, NAMES_BITS};
use gravity_program::GroupNames;

#[derive(Clone, Copy)]
pub(super) struct Names {
    table: u64,
    stride: usize,
    first: usize,
}

impl Names {
    pub(super) fn words(n: GroupNames, words: &[u64]) -> [u64; 2] {
        [
            words[n.word as usize],
            n.stride as u64 | (n.first as u64) << 16,
        ]
    }

    pub(super) fn read(table: u64, shape: u64) -> Option<Names> {
        (table != 0).then_some(Names {
            table,
            stride: shape as u16 as usize,
            first: (shape >> 16) as usize,
        })
    }

    #[inline(always)]
    pub(super) unsafe fn at(&self, q: *const u8) -> *const u64 {
        let number = *(q as *const u64) >> GroupNames::NUMBER_SHIFT;
        named(
            self.table,
            self.stride,
            number as usize & ((1 << NAMES_BITS) - 1),
        )
    }

    /// The fresh accumulator `a` of pair `q`'s group, of `keys` key words, takes its representatives.
    pub(super) unsafe fn represent(&self, a: &Rec<'_>, q: *const u8, keys: usize) {
        for i in 0..self.stride - 1 - keys {
            let w = *self.at(q).add(keys + i);
            if w != MINCODE_NONE {
                a.min_code(self.first + i, (w >> 32) as u32, w as u32);
            }
        }
    }
}
