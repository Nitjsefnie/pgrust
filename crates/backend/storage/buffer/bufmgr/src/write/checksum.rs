//! A page's checksum (storage/checksum_impl.h).

use types_core::BLCKSZ;

const N_SUMS: usize = 32;
const FNV_PRIME: u32 = 16777619;
const CHECKSUM_BASE_OFFSETS: [u32; N_SUMS] = [
    0x5B1F36E9, 0xB8525960, 0x02AB50AA, 0x1DE66D2A, 0x79FF467A, 0x9BB9F8A3, 0x217E7CD2, 0x83E13D2C,
    0xF8D4474F, 0xE39EB970, 0x42C6AE16, 0x993216FA, 0x7B093B5D, 0x98DAFF3C, 0xF718902A, 0x0B1C9CDB,
    0xE58F764B, 0x187636BC, 0x5D7B3BB1, 0xE73DE7DE, 0x92BEC979, 0xCCA6C0B2, 0x304A0979, 0x85AA43D4,
    0x783125BB, 0x6CA8EAA2, 0xE407EAC6, 0x4B5CFC3E, 0x9FBF8C76, 0x15CA20BE, 0xF2CA9FD3, 0x959BD756,
];

#[inline(always)]
fn comp(sum: &mut u32, value: u32) {
    let tmp = *sum ^ value;
    *sum = tmp.wrapping_mul(FNV_PRIME) ^ (tmp >> 17);
}

// pg_checksum_page (checksum_impl.h) of a page whose pd_checksum (bytes 8..10) the caller zeroed.
pub(super) fn page_checksum(page: &[u8; BLCKSZ], blkno: u32) -> u16 {
    // SAFETY: a whole page; the mask leaves a zeroed pd_checksum as it is.
    unsafe { page_checksum_raw(page.as_ptr(), blkno) }
}

// pg_checksum_page (checksum_impl.h) over a raw, possibly shared page
// image: pd_checksum (bytes 8..10) is computed as zero so the stored
// value doesn't feed itself. C temporarily zeroes the field in place;
// the verify side here may not own the image exclusively (uring lane),
// so mask the word instead of mutating.
//
// # Safety
// `page` must be readable for BLCKSZ bytes.
pub(crate) unsafe fn page_checksum_raw(page: *const u8, blkno: u32) -> u16 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx512f") {
        // SAFETY: the caller's contract, and the CPU has AVX-512F.
        return unsafe { rows_avx512(page, blkno) };
    } else if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the caller's contract, and the CPU has AVX2.
        return unsafe { rows_avx2(page, blkno) };
    }
    // SAFETY: the caller's contract.
    unsafe { rows(page, blkno) }
}

// The same rows by hand, their sums in registers: what the compiler makes of `rows` changes from build to build and took
// up to 1,400 instructions a page. A lane holds `sum ^ word`, the value `comp` multiplies, so that a word is a multiply, a
// shift and the exclusive or of both with the next word.
#[cfg(target_arch = "x86_64")]
macro_rules! rows_by_hand {
    ($name:ident, $feature:literal, $lanes:literal, $load:ident, $set:ident, $xor:ident, $step:expr) => {
        #[target_feature(enable = $feature)]
        unsafe fn $name(page: *const u8, blkno: u32) -> u16 {
            use core::arch::x86_64::*;
            const PARTS: usize = N_SUMS / $lanes;
            // SAFETY: the caller's contract: `part` of `row` lies inside the page; the vectors are as wide as the arrays.
            let words = |row: usize, part: usize| unsafe {
                $load(page.add(128 * row + 4 * $lanes * part).cast())
            };
            let (prime, zero) = ($set(FNV_PRIME as i32), $set(0));
            let mut first = CHECKSUM_BASE_OFFSETS;
            // SAFETY: the page's third word; pd_checksum in it counts as zero.
            first[2] ^= unsafe { page.cast::<u32>().add(2).read_unaligned() }
                & u32::from_ne_bytes([0xff, 0xff, 0, 0]);
            // SAFETY: as `words`.
            let mut sums: [_; PARTS] = core::array::from_fn(|p| unsafe {
                $xor($load(first.as_ptr().add($lanes * p).cast()), words(0, p))
            });
            for row in 1..BLCKSZ / (4 * N_SUMS) {
                for (p, s) in sums.iter_mut().enumerate() {
                    *s = $step(*s, prime, words(row, p));
                }
            }
            let mut all = zero;
            for mut s in sums {
                for _ in 0..3 {
                    s = $step(s, prime, zero);
                }
                all = $xor(all, s);
            }
            // SAFETY: any vector is an array of its lanes.
            let lanes: [u32; $lanes] = unsafe { core::mem::transmute(all) };
            fold(&lanes, blkno)
        }
    };
}
#[cfg(target_arch = "x86_64")]
rows_by_hand!(
    rows_avx512,
    "avx512f",
    16,
    _mm512_loadu_si512,
    _mm512_set1_epi32,
    _mm512_xor_si512,
    |s, prime, word| {
        _mm512_ternarylogic_epi32::<0x96>(
            _mm512_mullo_epi32(s, prime),
            _mm512_srli_epi32::<17>(s),
            word,
        )
    }
);
#[cfg(target_arch = "x86_64")]
rows_by_hand!(
    rows_avx2,
    "avx2",
    8,
    _mm256_loadu_si256,
    _mm256_set1_epi32,
    _mm256_xor_si256,
    |s, prime, word| {
        _mm256_xor_si256(
            _mm256_xor_si256(_mm256_mullo_epi32(s, prime), _mm256_srli_epi32::<17>(s)),
            word,
        )
    }
);

fn fold(sums: &[u32], blkno: u32) -> u16 {
    ((sums.iter().fold(0, |a, s| a ^ s) ^ blkno) % 65535 + 1) as u16
}

// The pd_checksum mask sits outside the lane loop: inside it the loop compiled to one scalar multiply a word; and the
// words are read where they lie: a row taken by value went through the stack.
#[inline(always)]
unsafe fn rows(page: *const u8, blkno: u32) -> u16 {
    // SAFETY: the word lies inside the page (unaligned read: page images are aligned in practice, fixtures may not be).
    let word = |i: usize| unsafe { page.cast::<u32>().add(i).read_unaligned() };
    let mut sums = CHECKSUM_BASE_OFFSETS;
    let mut masked = sums[2];
    comp(
        &mut masked,
        word(2) & u32::from_ne_bytes([0, 0, 0xff, 0xff]),
    );
    for row in 0..BLCKSZ / (4 * N_SUMS) {
        for (lane, sum) in sums.iter_mut().enumerate() {
            comp(sum, word(row * N_SUMS + lane));
        }
        if row == 0 {
            sums[2] = masked;
        }
    }
    for _ in 0..2 {
        for sum in sums.iter_mut() {
            comp(sum, 0);
        }
    }
    fold(&sums, blkno)
}

#[cfg(test)]
mod tests {
    use super::*;

    // checksum_impl.h word by word, pd_checksum read as zero.
    fn reference(page: &[u8], blkno: u32) -> u16 {
        let mut sums = CHECKSUM_BASE_OFFSETS;
        for (i, w) in page.chunks_exact(4).enumerate() {
            let mut v = u32::from_ne_bytes(w.try_into().unwrap());
            if i == 2 {
                v &= u32::from_ne_bytes([0, 0, 0xff, 0xff]);
            }
            comp(&mut sums[i % N_SUMS], v);
        }
        for _ in 0..2 {
            sums.iter_mut().for_each(|s| comp(s, 0));
        }
        ((sums.into_iter().fold(0, |a, s| a ^ s) ^ blkno) % 65535 + 1) as u16
    }

    #[test]
    fn every_path_gives_the_reference_checksum() {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for blkno in 0..200u32 {
            let mut buf = vec![0u8; BLCKSZ + 1];
            for b in buf.iter_mut() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *b = x as u8;
            }
            // an aligned and an unaligned image, each with a stored checksum that must not feed the result
            let at = (blkno % 2) as usize;
            let want = reference(&buf[at..at + BLCKSZ], blkno);
            // SAFETY: BLCKSZ readable bytes from `at`.
            unsafe {
                assert_eq!(page_checksum_raw(buf.as_ptr().add(at), blkno), want);
                assert_eq!(rows(buf.as_ptr().add(at), blkno), want);
                #[cfg(target_arch = "x86_64")]
                if std::arch::is_x86_feature_detected!("avx2") {
                    assert_eq!(rows_avx2(buf.as_ptr().add(at), blkno), want);
                }
            }
            let mut page: [u8; BLCKSZ] = buf[at..at + BLCKSZ].try_into().unwrap();
            page[8..10].fill(0);
            assert_eq!(page_checksum(&page, blkno), want);
        }
    }
}
