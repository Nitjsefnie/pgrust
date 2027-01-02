//! Index entries whose keys are integers of eight bytes together, as words of 16 bytes; the sort takes some 50 each.
use std::cmp::Reverse;
use std::collections::binary_heap::{BinaryHeap, PeekMut};

use ::mcx::{std_vec_reserve, std_vec_with_capacity};
use ::types_error::PgResult;
use ::types_tuple::itemptr::{
    ItemPointerData, ItemPointerGetBlockNumber, ItemPointerGetOffsetNumber,
};
use nbtree::itup::{set_t_info, set_t_tid, INDEX_NULL_MASK};
use tuplesort::SortComparator;

/// A tuple: header and eight bytes of keys or NULL bits.
pub(crate) type Image = [u64; 2];
const TUPLE: u16 = 16;
const BYTES_IN_SORT: usize = 40;
/// The entries sorted together, and the most that lie in one stretch: a larger one would be copied as it grows.
pub(crate) const PIECE: usize = 1 << 16;
/// A word: a bit that parts NULLs, the key in the index's order, the TID.
const PART: u32 = 112;
const TID: u32 = 48;

/// A key column's place in the key bytes, and the bits to flip so that its unsigned order is the index's.
#[derive(Clone, Copy, Default)]
struct Col {
    at: u32,
    bits: u32,
    flip: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Code {
    cols: [Col; 4],
    pub(crate) n: usize,
    nulls_first: bool,
}

pub(crate) fn tid_bits(tid: &ItemPointerData) -> u64 {
    u64::from(ItemPointerGetBlockNumber(tid)) << 16 | u64::from(ItemPointerGetOffsetNumber(tid))
}

impl Code {
    /// `cols`: each column's comparator and whether it descends. `None`: no eight bytes of integers.
    pub(crate) fn new(cols: &[(SortComparator, bool)], nulls_first: bool) -> Option<Code> {
        let mut code = Code {
            cols: [Col::default(); 4],
            n: cols.len(),
            nulls_first,
        };
        let mut at = 0u32;
        for (i, &(cmp, desc)) in cols.iter().enumerate() {
            let (bits, signed) = match cmp {
                SortComparator::Int16 => (16, true),
                SortComparator::Int32 => (32, true),
                SortComparator::Uint32 => (32, false),
                SortComparator::SignedI64 => (64, true),
                _ => return None,
            };
            let sign = if signed { 1 << (bits - 1) } else { 0 };
            at = at.next_multiple_of(bits);
            let flip = if desc {
                (u64::MAX >> (64 - bits)) ^ sign
            } else {
                sign
            };
            *code.cols.get_mut(i)? = Col { at, bits, flip };
            at += bits;
        }
        (at <= 64).then_some(code)
    }

    fn cols(&self) -> &[Col] {
        &self.cols[..self.n]
    }

    pub(crate) fn data(&self, values: &[datum::Datum]) -> u64 {
        self.cols().iter().zip(values).fold(0, |d, (c, v)| {
            d | (v.as_u64() & u64::MAX >> (64 - c.bits)) << c.at
        })
    }

    /// `data`: the key bytes, `None` for a NULL.
    fn word(&self, tid: u64, data: Option<u64>) -> u128 {
        let key = data.map_or(0, |d| {
            self.cols().iter().fold(0u64, |k, c| {
                k.checked_shl(c.bits).unwrap_or(0)
                    | (d >> c.at & u64::MAX >> (64 - c.bits)) ^ c.flip
            })
        });
        u128::from(data.is_none() != self.nulls_first) << PART
            | u128::from(key) << TID
            | u128::from(tid)
    }

    fn is_null(&self, word: u128) -> bool {
        (word >> PART == 1) != self.nulls_first
    }

    pub(crate) fn image(&self, word: u128) -> Image {
        let (null, mut key) = (self.is_null(word), (word >> TID) as u64);
        let data = self.cols().iter().rev().fold(0, |d, c| {
            let v = (key & u64::MAX >> (64 - c.bits)) ^ c.flip;
            key = key.checked_shr(c.bits).unwrap_or(0);
            d | v << c.at
        });
        let mut out = [0, if null { 0 } else { data }];
        let t = out.as_mut_ptr().cast::<u8>();
        // SAFETY: `out` starts with the header's eight bytes
        unsafe {
            set_t_tid(t, ItemPointerData::new((word >> 16) as u32, word as u16));
            set_t_info(t, TUPLE | if null { INDEX_NULL_MASK } else { 0 });
        }
        out
    }

    /// A unique index may not have both.
    pub(crate) fn same_key(&self, a: u128, b: u128) -> bool {
        a >> TID == b >> TID && !self.is_null(a)
    }
}

pub(crate) struct Words {
    pub(crate) code: Code,
    pub(crate) pieces: Vec<Vec<u128>>,
    len: usize,
    most: usize,
}

impl Words {
    /// No more entries than the sort would hold in `kib`.
    pub(crate) fn new(code: Code, kib: i32) -> Words {
        Words {
            code,
            pieces: Vec::new(),
            len: 0,
            most: kib as usize * 1024 / BYTES_IN_SORT,
        }
    }

    /// `false`: the entry was not taken, for its form or for want of room.
    pub(crate) fn put(&mut self, tid: u64, data: Option<u64>) -> PgResult<bool> {
        if self.len >= self.most || data.is_none() && self.code.n > 1 {
            return Ok(false);
        }
        let word = self.code.word(tid, data);
        self.len += 1;
        match self.pieces.last_mut() {
            Some(p) if p.len() < p.capacity() => p.push(word),
            _ => self.put_with_room(word)?,
        }
        Ok(true)
    }

    #[cold]
    fn put_with_room(&mut self, word: u128) -> PgResult<()> {
        let first = self.pieces.is_empty();
        if let Some(p) = self.pieces.last_mut().filter(|p| p.len() < PIECE) {
            std_vec_reserve("index entries", p, p.len())?;
            p.push(word);
            return Ok(());
        }
        let mut p = std_vec_with_capacity("index entries", if first { 64 } else { PIECE })?;
        p.push(word);
        std_vec_reserve("index entries", &mut self.pieces, 1)?;
        self.pieces.push(p);
        Ok(())
    }

    /// `put` of a formed tuple.
    pub(crate) fn put_image(&mut self, image: &[u8]) -> PgResult<bool> {
        let Ok(t) = <&[u8; TUPLE as usize]>::try_from(image) else {
            return Ok(false);
        };
        let half = |i: usize| u16::from_ne_bytes([t[i], t[i + 1]]);
        let tid = u64::from(half(0)) << 32 | u64::from(half(2)) << 16 | u64::from(half(4));
        let null = half(6) & INDEX_NULL_MASK != 0;
        self.put(
            tid,
            (!null).then(|| u64::from_ne_bytes(t[8..].try_into().expect("eight bytes"))),
        )
    }

    pub(crate) fn sort(&mut self) -> PgResult<()> {
        for p in &mut self.pieces {
            tuplesort::cfi()?;
            p.sort_unstable();
        }
        Ok(())
    }

    /// Every entry to `put` as a scan brings them: each piece in its TIDs' order, and freed behind it.
    pub(crate) fn hand_over(self, put: &mut dyn FnMut(&Image) -> PgResult<()>) -> PgResult<()> {
        for mut p in self.pieces {
            p.sort_unstable_by_key(|w| w & ((1 << TID) - 1));
            for w in p {
                put(&self.code.image(w))?;
            }
        }
        Ok(())
    }
}

/// The entries of sorted pieces in the index's order.
pub(crate) struct Merge {
    pub(crate) words: Words,
    at: Vec<usize>,
    heap: BinaryHeap<Reverse<(u128, usize)>>,
}

impl Merge {
    pub(crate) fn new(words: Words) -> PgResult<Merge> {
        let n = words.pieces.len();
        let mut heads = std_vec_with_capacity("index entries", n)?;
        heads.extend(
            words
                .pieces
                .iter()
                .enumerate()
                .filter_map(|(i, p)| Some(Reverse((*p.first()?, i)))),
        );
        Ok(Merge {
            words,
            at: ::mcx::std_vec_from_elem("index entries", 0, n)?,
            heap: heads.into(),
        })
    }

    pub(crate) fn peek(&self) -> Option<u128> {
        self.heap.peek().map(|top| top.0 .0)
    }

    pub(crate) fn pop(&mut self) {
        let Some(mut top) = self.heap.peek_mut() else {
            return;
        };
        let i = top.0 .1;
        self.at[i] += 1;
        match self.words.pieces[i].get(self.at[i]) {
            Some(&next) => *top = Reverse((next, i)),
            None => drop(PeekMut::pop(top)),
        }
    }
}

#[cfg(test)]
#[path = "words_tests.rs"]
mod tests;
