//! A block of fixed rows by columns: each word column less its least value, in the bytes its widest takes.
use memledger::ChargedVecMut;

use super::word_at;
use crate::{Error, Result};

/// The words of a row at most.
const COLS: usize = 64;
const HEAD: usize = 2;
const COL: usize = 9;
/// What a word's load or store reaches past its bytes.
const TAIL: usize = 8;

/// The packed bytes of `n` words in columns of these widths.
fn packed_len(n: usize, widths: impl ExactSizeIterator<Item = usize> + Clone) -> usize {
    let (cols, row) = (widths.len(), widths.clone().sum::<usize>());
    let last: usize = widths.take(n % cols).sum();
    HEAD + COL * cols + n / cols * row + last + TAIL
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

/// `raw`, rows of `stride` words, appended to `out`; false with nothing appended where that is no shorter.
pub(super) fn pack(raw: &[u8], stride: usize, out: &mut ChargedVecMut<'_, u8>) -> bool {
    let n = raw.len() / 8;
    let packs = (1..=COLS).contains(&stride) && stride <= n && raw.len().is_multiple_of(8);
    packs && unrolled!(stride, pack_rows(raw, stride, out))
}

fn pack_rows<const S: usize>(raw: &[u8], stride: usize, out: &mut ChargedVecMut<'_, u8>) -> bool {
    let stride = if S == 0 { stride } else { S };
    let rows = raw.chunks_exact(8 * stride);
    let last = rows.remainder(); // cut, or empty
    let mut ends = [(i64::MAX, i64::MIN); COLS];
    let mut widen = |row: &[u8]| {
        for (e, w) in ends[..stride].iter_mut().zip(row.chunks_exact(8)) {
            let v = word_at(w) as i64;
            *e = (e.0.min(v), e.1.max(v));
        }
    };
    rows.clone().for_each(&mut widen);
    widen(last);
    let mut cols = [(0u64, 0usize); COLS];
    let cols = &mut cols[..stride];
    for (c, (lo, hi)) in cols.iter_mut().zip(ends) {
        let bits = 64 - (hi as u64).wrapping_sub(lo as u64).leading_zeros();
        *c = (lo as u64, bits.div_ceil(8) as usize);
    }
    let len = packed_len(raw.len() / 8, cols.iter().map(|c| c.1));
    if len >= raw.len() {
        return false;
    }
    let from = out.len();
    out.resize(from + len, 0); // alloc: Exec charged out.owner()
    let (head, body) = out[from..].split_at_mut(HEAD + COL * stride);
    head[..HEAD].copy_from_slice(&(stride as u16).to_le_bytes());
    for (h, c) in head[HEAD..].chunks_exact_mut(COL).zip(&*cols) {
        h[..8].copy_from_slice(&c.0.to_le_bytes());
        h[8] = c.1 as u8;
    }
    let mut at = 0;
    let mut put = |row: &[u8]| {
        for (w, &(lo, width)) in row.chunks_exact(8).zip(&*cols) {
            // its zero high bytes are the next word's to write
            body[at..at + 8].copy_from_slice(&word_at(w).wrapping_sub(lo).to_le_bytes());
            at += width;
        }
    };
    rows.for_each(&mut put);
    put(last);
    true
}

/// What `pack` packed, into `dst` whole.
pub(super) fn unpack(enc: &[u8], dst: &mut [u8]) -> Result<()> {
    let n = dst.len() / 8;
    let stride = enc
        .get(..HEAD)
        .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let reads = (1..=COLS).contains(&stride) && stride <= n && dst.len().is_multiple_of(8);
    let read = reads.then(|| unrolled!(stride, unpack_rows(enc, stride, dst)));
    read.flatten()
        .ok_or_else(|| Error::host("gravity: spill: a sort run's packed block does not read"))
}

fn unpack_rows<const S: usize>(enc: &[u8], stride: usize, dst: &mut [u8]) -> Option<()> {
    let stride = if S == 0 { stride } else { S };
    let (head, body) = enc.split_at_checked(HEAD + COL * stride)?;
    let mut cols = [(0u64, 0usize, 0u64); COLS];
    let cols = &mut cols[..stride];
    for (c, h) in cols.iter_mut().zip(head[HEAD..].chunks_exact(COL)) {
        let past = 64u32.checked_sub(8 * h[8] as u32)?;
        *c = (
            word_at(h),
            h[8] as usize,
            u64::MAX.checked_shr(past).unwrap_or(0),
        );
    }
    if enc.len() != packed_len(dst.len() / 8, cols.iter().map(|c| c.1)) {
        return None;
    }
    let mut at = 0;
    let mut row = |words: &mut [u8]| {
        for (w, &(lo, width, mask)) in words.chunks_exact_mut(8).zip(&*cols) {
            let v = word_at(&body[at..at + 8]) & mask;
            w.copy_from_slice(&v.wrapping_add(lo).to_le_bytes());
            at += width;
        }
    };
    let mut rows = dst.chunks_exact_mut(8 * stride);
    rows.by_ref().for_each(&mut row);
    row(rows.into_remainder());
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
                // the other columns constant, so that a wide one packs too; the last row cut
                let words: Vec<u64> = (0..1021)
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
    fn a_block_no_shorter_or_cut_is_refused() {
        let wide: Vec<u64> = (0..64u64)
            .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .collect();
        assert!(
            packed(&wide, 1).is_none() && packed(&wide, 65).is_none() && packed(&[1], 1).is_none()
        );
        let good = packed(&(0..1000).collect::<Vec<_>>(), 1).expect("packs");
        for cut in [0, 1, 5, good.len() - 1] {
            assert!(unpack(&good[..cut], &mut [0; 8000]).is_err());
        }
        for (at, to) in [(0, 0), (0, 2), (10, 9), (10, 3)] {
            let mut bad = good.clone();
            bad[at] = to;
            assert!(unpack(&bad, &mut [0; 8000]).is_err(), "{at} {to}");
        }
    }
}
