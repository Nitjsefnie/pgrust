//! bitvec.c: the distances of pgvector on PostgreSQL's own type bit.

use datum::Datum;
use types_error::{PgError, PgResult, ERRCODE_DATA_EXCEPTION};
use types_fmgr::{FmgrInfo, FunctionCallInfoBaseData as Fcinfo};

/// The bits of two values of one length. Payload of a bit value: i32 length in bits, then the bytes.
fn two_bits<'a>(fcinfo: &'a Fcinfo) -> PgResult<(&'a [u8], &'a [u8])> {
    // SAFETY: strict fns — args 0 and 1 are bit values.
    let (a, b) = unsafe {
        (
            fcinfo.arg_varlena_packed(0)?.data(),
            fcinfo.arg_varlena_packed(1)?.data(),
        )
    };
    let (Some((la, a)), Some((lb, b))) = (a.split_first_chunk::<4>(), b.split_first_chunk::<4>())
    else {
        return Err(PgError::error("corrupt bit datum").into());
    };
    let (la, lb) = (i32::from_ne_bytes(*la), i32::from_ne_bytes(*lb));
    if la != lb {
        return Err(
            PgError::error(format!("different bit lengths {la} and {lb}"))
                .with_sqlstate(ERRCODE_DATA_EXCEPTION)
                .into(),
        );
    }
    Ok((a, b))
}

/// The ones of `N` combinations of each pair of words.
#[inline(always)]
fn count_ones<const N: usize>(a: &[u8], b: &[u8], of: impl Fn(u64, u64) -> [u64; N]) -> [u64; N] {
    let mut ones = [0u64; N];
    let mut add = |x: u64, y: u64| {
        for (n, w) in ones.iter_mut().zip(of(x, y)) {
            *n += w.count_ones() as u64;
        }
    };
    let (wa, ra) = a.as_chunks::<8>();
    let (wb, rb) = b.as_chunks::<8>();
    for (x, y) in wa.iter().zip(wb) {
        add(u64::from_ne_bytes(*x), u64::from_ne_bytes(*y));
    }
    for (x, y) in ra.iter().zip(rb) {
        add(*x as u64, *y as u64);
    }
    ones
}

/// `$name(a, b)`, with the processor's own count of ones where it has one.
macro_rules! counted {
    ($name:ident, $n:literal, $of:expr) => {
        fn $name(a: &[u8], b: &[u8]) -> [u64; $n] {
            #[cfg(target_arch = "x86_64")]
            {
                #[target_feature(enable = "popcnt")]
                fn quick(a: &[u8], b: &[u8]) -> [u64; $n] {
                    count_ones(a, b, $of)
                }
                if std::arch::is_x86_feature_detected!("popcnt") {
                    // SAFETY: the feature was asked for just above.
                    return unsafe { quick(a, b) };
                }
            }
            count_ones(a, b, $of)
        }
    };
}

counted!(differing, 1, |x, y| [x ^ y]);
counted!(shared, 3, |x, y| [x & y, x, y]);

pub fn fc_hamming_distance(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two_bits(fcinfo)?;
    Ok(Datum::from_f64(differing(a, b)[0] as f64))
}

pub fn fc_jaccard_distance(_f: Option<&mut FmgrInfo>, fcinfo: &mut Fcinfo) -> PgResult<Datum> {
    let (a, b) = two_bits(fcinfo)?;
    let [both, in_a, in_b] = shared(a, b);
    Ok(Datum::from_f64(if both == 0 {
        1.0
    } else {
        1.0 - both as f64 / (in_a + in_b - both) as f64
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Lengths with and without a rest after the whole words.
    #[test]
    fn ones_are_counted_in_words_and_in_the_rest() {
        for n in [0usize, 1, 7, 8, 9, 64, 75] {
            let a: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            let b: Vec<u8> = (0..n).map(|i| (i * 101 + 3) as u8).collect();
            let sum = |f: &dyn Fn(u8, u8) -> u8| {
                a.iter()
                    .zip(&b)
                    .map(|(x, y)| f(*x, *y).count_ones() as u64)
                    .sum::<u64>()
            };
            assert_eq!(differing(&a, &b), [sum(&|x, y| x ^ y)]);
            assert_eq!(
                shared(&a, &b),
                [sum(&|x, y| x & y), sum(&|x, _| x), sum(&|_, y| y)]
            );
        }
    }
}
