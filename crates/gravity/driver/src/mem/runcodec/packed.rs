//! A block of fixed rows by columns: each word less its least value, in as many bits as its widest takes. A word whose
//! halves take fewer bits apart (two keys in one word) is two columns, and a column that repeats another is not stored.
use memledger::ChargedVecMut;

use super::word_at;
use crate::{Error, Result};

/// The words of a row at most.
pub(super) const COLS: usize = 64;
/// The words of a row, the columns.
const HEAD: usize = 3;
/// A column: its first bit in the row, its bits, its word (`HIGH`: that word's high half).
const COL: usize = 4;
const HIGH: u8 = 1 << 7;
/// What a column's load or store reaches past its bytes.
const TAIL: usize = 8;
/// A column's bits at most: with the 7 its first byte may hold ahead of it, in one load.
const WIDEST: u32 = 56;

/// A word's part: `(w >> shift & mask) - least`.
#[derive(Clone, Copy, Default)]
struct Col {
    word: usize,
    shift: u32,
    mask: u64,
    least: u64,
    range: u64,
    /// Its first bit in the packed row.
    at: usize,
    stored: bool,
}

impl Col {
    fn bits(&self) -> u32 {
        64 - self.range.leading_zeros()
    }

    #[inline(always)]
    fn of(&self, row: &[u8]) -> u64 {
        (word_at(&row[8 * self.word..]) >> self.shift & self.mask).wrapping_sub(self.least)
    }
}

/// `f::<S>(args)` with the row's words known to the compiler where they are few, else 0.
macro_rules! unrolled {
    ($stride:expr, $f:ident($($a:expr),*)) => {
        match $stride {
            2 => $f::<2>($($a),*),
            3 => $f::<3>($($a),*),
            4 => $f::<4>($($a),*),
            5 => $f::<5>($($a),*),
            6 => $f::<6>($($a),*),
            _ => $f::<0>($($a),*),
        }
    };
}

/// The halves of word `word` as columns, high first.
fn halves<'a>(rows: impl Iterator<Item = &'a [u8]>, word: usize) -> [Col; 2] {
    let mut ends = [(u32::MAX, 0u32); 2];
    for row in rows {
        let w = word_at(&row[8 * word..]);
        for (e, h) in ends.iter_mut().zip([(w >> 32) as u32, w as u32]) {
            *e = (e.0.min(h), e.1.max(h));
        }
    }
    let half = |shift, (lo, hi): (u32, u32)| Col {
        word,
        shift,
        mask: u32::MAX as u64,
        least: lo as u64,
        range: (hi - lo) as u64,
        ..Col::default()
    };
    [half(32, ends[0]), half(0, ends[1])]
}

/// `raw`, rows of `stride` words, appended to `out`; false with nothing appended where that is no shorter.
pub(super) fn pack(raw: &[u8], stride: usize, out: &mut ChargedVecMut<'_, u8>) -> bool {
    let packs =
        (1..=COLS).contains(&stride) && !raw.is_empty() && raw.len().is_multiple_of(8 * stride);
    packs && unrolled!(stride, pack_rows(raw, stride, out))
}

fn pack_rows<const S: usize>(raw: &[u8], stride: usize, out: &mut ChargedVecMut<'_, u8>) -> bool {
    let stride = if S == 0 { stride } else { S };
    let rows = raw.chunks_exact(8 * stride);
    let mut ends = [(i64::MAX, i64::MIN); COLS];
    for row in rows.clone() {
        for (e, w) in ends[..stride].iter_mut().zip(row.chunks_exact(8)) {
            let v = word_at(w) as i64;
            *e = (e.0.min(v), e.1.max(v));
        }
    }
    let (mut cols, mut n) = ([Col::default(); 2 * COLS], 0);
    // what the constant parts make of each word: the row to which the columns are added
    let mut base = [0u64; COLS];
    for (word, &(lo, hi)) in ends[..stride].iter().enumerate() {
        let whole = Col {
            word,
            mask: u64::MAX,
            least: lo as u64,
            range: (hi as u64).wrapping_sub(lo as u64),
            ..Col::default()
        };
        let mut parts = [whole, Col::default()];
        if whole.bits() > 32 {
            let two = halves(rows.clone(), word);
            if whole.bits() > WIDEST || two[0].bits() + two[1].bits() < whole.bits() {
                parts = two;
            }
        }
        for c in parts {
            base[word] = base[word].wrapping_add(c.least << c.shift);
            if c.range != 0 {
                cols[n] = c;
                n += 1;
            }
        }
    }
    let mut bits = 0;
    for i in 0..n {
        let (before, c) = cols[..=i].split_at_mut(i);
        let c = &mut c[0];
        let same =
            |b: &&Col| b.stored && b.range == c.range && rows.clone().all(|r| b.of(r) == c.of(r));
        match before.iter().find(same) {
            Some(b) => c.at = b.at,
            None => {
                (c.at, c.stored) = (bits, true);
                bits += c.bits() as usize;
            }
        }
    }
    let cols = &mut cols[..n];
    let (head, size) = (HEAD + 8 * stride + COL * n, bits.div_ceil(8));
    let len = head + rows.len() * size + TAIL;
    if len >= raw.len() {
        return false;
    }
    let from = out.len();
    out.resize(from + len, 0); // alloc: Exec charged out.owner()
    let (h, body) = out[from..].split_at_mut(head);
    h[..2].copy_from_slice(&(stride as u16).to_le_bytes());
    h[2] = n as u8;
    let (words, h) = h[HEAD..].split_at_mut(8 * stride);
    for (h, b) in words.chunks_exact_mut(8).zip(&base) {
        h.copy_from_slice(&b.to_le_bytes());
    }
    for (h, c) in h.chunks_exact_mut(COL).zip(&*cols) {
        h[..2].copy_from_slice(&(c.at as u16).to_le_bytes());
        h[2] = c.bits() as u8;
        h[3] = c.word as u8 | if c.shift == 0 { 0 } else { HIGH };
    }
    // the stored ones first
    cols.sort_unstable_by_key(|c| (!c.stored, c.at));
    let cols = &cols[..cols.partition_point(|c| c.stored)];
    for (i, row) in rows.enumerate() {
        let to = &mut body[i * size..][..size + TAIL];
        for c in cols {
            let b = &mut to[c.at / 8..c.at / 8 + 8];
            let v = word_at(b) | c.of(row) << (c.at % 8);
            b.copy_from_slice(&v.to_le_bytes());
        }
    }
    true
}

/// A column as a row is read.
#[derive(Clone, Copy, Default)]
struct Read {
    byte: usize,
    bit: u32,
    mask: u64,
    word: usize,
    shift: u32,
}

/// What `pack` packed, into `dst` whole.
pub(super) fn unpack(enc: &[u8], dst: &mut [u8]) -> Result<()> {
    unpack_at(enc, dst.len(), 0, dst)
}

/// Of the `raw` bytes `pack` packed those from `from` on, whole rows, into `dst`.
pub(super) fn unpack_at(enc: &[u8], raw: usize, from: usize, dst: &mut [u8]) -> Result<()> {
    let stride = enc
        .get(..HEAD)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let rows = |n: usize| n.is_multiple_of(8 * stride);
    let reads = (1..=COLS).contains(&stride)
        && rows(raw)
        && rows(from)
        && rows(dst.len())
        && from + dst.len() <= raw;
    let read = reads.then(|| unrolled!(stride, unpack_rows(enc, stride, raw, from, dst)));
    read.flatten()
        .ok_or_else(|| Error::host("gravity: spill: a sort run's packed block does not read"))
}

fn unpack_rows<const S: usize>(
    enc: &[u8],
    stride: usize,
    raw: usize,
    from: usize,
    dst: &mut [u8],
) -> Option<()> {
    let stride = if S == 0 { stride } else { S };
    let n = enc[2] as usize;
    let (head, body) = enc.split_at_checked(HEAD + 8 * stride + COL * n)?;
    let (words, head) = head[HEAD..].split_at(8 * stride);
    let mut base = [0u64; COLS];
    for (b, h) in base.iter_mut().zip(words.chunks_exact(8)) {
        *b = word_at(h);
    }
    let (mut cols, mut bits) = ([Read::default(); 2 * COLS], 0);
    for (c, h) in cols.get_mut(..n)?.iter_mut().zip(head.chunks_exact(COL)) {
        let (at, wide, word) = (
            u16::from_le_bytes([h[0], h[1]]) as usize,
            h[2] as u32,
            (h[3] & !HIGH) as usize,
        );
        if !(1..=WIDEST).contains(&wide) || word >= stride {
            return None;
        }
        bits = bits.max(at + wide as usize);
        *c = Read {
            byte: at / 8,
            bit: at as u32 % 8,
            mask: u64::MAX >> (64 - wide),
            word,
            shift: if h[3] & HIGH == 0 { 0 } else { 32 },
        };
    }
    let (cols, size) = (&cols[..n], bits.div_ceil(8));
    if body.len() != raw / (8 * stride) * size + TAIL {
        return None;
    }
    let body = &body[from / (8 * stride) * size..];
    let mut words = [0u64; COLS];
    for (i, to) in dst.chunks_exact_mut(8 * stride).enumerate() {
        let row = &body[i * size..][..size + TAIL];
        words[..stride].copy_from_slice(&base[..stride]);
        for c in cols {
            let v = word_at(&row[c.byte..c.byte + 8]) >> c.bit & c.mask;
            let w = &mut words[c.word % COLS];
            *w = w.wrapping_add(v << c.shift);
        }
        for (to, w) in to.chunks_exact_mut(8).zip(&words[..stride]) {
            to.copy_from_slice(&w.to_le_bytes());
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(words: &[u64], stride: usize) -> Option<Vec<u8>> {
        let raw: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut out = memledger::ChargedVec::<u8>::new(None, memledger::Kind::Sort);
        let shorter = pack(&raw, stride, &mut out.vec_mut());
        shorter.then(|| {
            let mut back = vec![0xAA; raw.len()]; // alloc: Cold
            unpack(&out, &mut back).expect("reads back");
            assert_eq!(back, raw, "stride {stride}");
            out.to_vec()
        })
    }

    #[test]
    fn every_width_reads_back() {
        let mut x = 7u64;
        let mut next = || {
            x = x.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
            x ^ x >> 29
        };
        for bits in 0..=64u32 {
            for stride in [1, 2, 3, 4, 5, 6, 7, 64] {
                let mask = u64::MAX.checked_shr(64 - bits).unwrap_or(0);
                // the other columns constant, so that a wide one packs too
                let words: Vec<u64> = (0..1024 / stride * stride)
                    .map(|i| {
                        if i % stride == 0 {
                            (next() & mask).wrapping_sub(mask / 2)
                        } else {
                            i as u64 % stride as u64
                        }
                    })
                    .collect();
                assert!(
                    packed(&words, stride).is_some() || (stride == 1 && bits > 56),
                    "{bits} {stride}"
                );
            }
        }
    }

    #[test]
    fn two_keys_in_a_word_and_one_beside_it_are_stored_once() {
        // a customer and its order in one word, the order again, a price below and above zero
        let rows = 341u64;
        let words: Vec<u64> = (0..rows)
            .flat_map(|i| {
                let order = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 41;
                [
                    (70_000 + i * 3) << 32 | order,
                    order ^ 1 << 31,
                    (i * 9).wrapping_sub(1500),
                ]
            })
            .collect();
        // 10 bits of customer, 23 of order, 12 of price
        let len = packed(&words, 3).expect("packs").len();
        assert_eq!(
            len,
            HEAD + 3 * 8 + 4 * COL + rows as usize * 45usize.div_ceil(8) + TAIL
        );
        // one order beside its key's differs: as wide a column, stored
        let mut near = words;
        near[3 * 100 + 1] ^= 1;
        assert!(packed(&near, 3).expect("packs").len() > len);
    }

    #[test]
    fn a_block_no_shorter_or_cut_is_refused() {
        let wide: Vec<u64> = (0..64u64)
            .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .collect();
        assert!(
            packed(&wide, 1).is_none()
                && packed(&wide, 65).is_none()
                && packed(&[1], 1).is_none()
                && packed(&[0; 100], 3).is_none()
        );
        let good = packed(&(0..1000).collect::<Vec<_>>(), 1).expect("packs");
        for cut in [0, 1, 5, good.len() - 1] {
            assert!(unpack(&good[..cut], &mut [0; 8000]).is_err());
        }
        // the words, a column's place, its bits, its word
        for (at, to) in [
            (0, 0),
            (0, 2),
            (2, 2),
            (11, 8),
            (13, 57),
            (13, 0),
            (13, 3),
            (14, 1),
        ] {
            let mut bad = good.clone();
            bad[at] = to;
            assert!(unpack(&bad, &mut [0; 8000]).is_err(), "{at} {to}");
        }
    }
}
